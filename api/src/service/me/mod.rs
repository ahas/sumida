pub mod dto;

use chrono::Utc;
use dto::*;
use entity::access_logs::{AccessMethod, AccessResultCode};
use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::{NotSet, Set, Unchanged};
use sea_orm::{ActiveModelTrait, EntityTrait, IntoActiveModel, Select};
use sea_orm_crud::Optional;
use serde_json::json;

use crate::SumidaState;
use crate::service::auth::helper::verify_password;
use crate::service::user::UserService;
use crate::service::user_verification::UserVerificationService;
use crate::util::user::hash_password;

/// The verification code kind that proves a change of one's own password or email.
pub const ACCOUNT_CHANGE_KIND: &str = "account-change";

pub struct MeService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> MeService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// `/me` is always the session's own row, so no row scope is attached. Its columns and joins must be
  /// the same as `/users` so the response shapes do not split, so it uses `UserService`'s as they are.
  fn default_query_with(query: Select<Users>) -> Select<Users> {
    UserService::<S>::default_query_with(query)
  }

  pub async fn get_session(&self) -> Result<Option<Me>, SumidaError> {
    if !self.session.profile.is_authorized {
      return Err(SumidaError::NoCredentials);
    }

    let Some(mut me_session) = Self::default_query_with(Users::find_by_id(self.session.profile.id))
      .into_model::<Me>()
      .one(self.state.db())
      .await?
    else {
      return Ok(None);
    };

    me_session.first_seen_at = self.session.profile.first_seen_at;
    me_session.last_seen_at = self.session.profile.last_seen_at;

    Ok(Some(me_session))
  }

  pub async fn update_me(&mut self, data: UpdateMe) -> Result<entity::users::Model, SumidaError> {
    let state = self.state.clone();
    let db = state.db();
    let user_id = self.session.profile.id;
    let username = self.session.profile.username.clone();
    let Optional(password) = data.password.clone();
    let Optional(current_password) = data.current_password.clone();
    let Optional(verification_code) = data.verification_code.clone();

    let mut model: entity::users::ActiveModel = data.into_active_model();
    model.id = Unchanged(user_id);
    model.username = Set(username.clone());

    let current = Users::find_by_id(user_id).one(db).await?.ok_or(SumidaError::InvalidAccount)?;
    let email_changes = matches!(&model.email, Set(email) if *email != current.email);

    // Password and email changes hand the account over: the password is the login, and the email is
    // where reset codes go. So besides the credential the request carries (which may be a briefly
    // stolen cookie or token), one more proof is required. A secure key holds only what it was given,
    // so it cannot change the account itself.
    if password.is_some() || email_changes {
      if self.session.profile.api_key.is_some() {
        return Err(SumidaError::NoAccessPermission);
      }
      self.prove(&current, current_password, verification_code).await?;
    }

    if let Some(ref password) = password {
      model.password = Set(hash_password(password).map_err(|e| SumidaError::Unsupported(e.to_string()))?);
      // A new password voids every session and token issued before it, since the reason to change
      // it is that they may be in someone else's hands.
      model.credentials_reset_at = Set(Some(Utc::now()));
    }

    model.role_id = NotSet;
    model.organization_id = NotSet;
    model.is_admin = NotSet;
    model.is_enabled = NotSet;

    self.session.identify(db).await?;

    let updated = Users::update(model).exec(db).await?;

    // The changer's own cookie session is set up anew after the reset, so they stay logged in. A token
    // that came in a header must be issued again.
    if password.is_some() && !self.session.is_request_local().await {
      let expiry = self.session.profile.expiry;
      self.session.authorize(user_id, &username, expiry, db).await?;
    }

    Ok(updated)
  }

  /// The proof for a password or email change. With a verification code (`account-change`) it checks
  /// that, otherwise the current password. A wrong password is recorded like a failed login and falls
  /// under the same lockout rule; otherwise this path would be a password check with no lockout.
  async fn prove(
    &mut self,
    user: &entity::users::Model,
    current_password: Option<String>,
    verification_code: Option<String>,
  ) -> Result<(), SumidaError> {
    let state = self.state.clone();
    let db = state.db();

    if let Some(code) = verification_code {
      let verifier = UserVerificationService::<S>::new(self.state.clone(), self.session.clone());
      return if verifier.verify(ACCOUNT_CHANGE_KIND, user.id, &code, db).await? {
        Ok(())
      } else {
        Err(SumidaError::VerificationFailed)
      };
    }

    let Some(current_password) = current_password else {
      return Err(SumidaError::VerificationFailed);
    };
    if verify_password(&current_password, &user.password) {
      return Ok(());
    }

    self
      .session
      .write_log(Some(user.id), AccessMethod::Password, AccessResultCode::PasswordMismatch, db)
      .await?;
    let banned = self.session.ban_if_exceeded_limit(Some(user.id), db).await?;

    Err(if banned { SumidaError::AccountBanned } else { SumidaError::VerificationFailed })
  }

  pub async fn get_prefs(&self) -> Result<serde_json::Value, SumidaError> {
    let db = self.state.db();
    let pref = UserPrefs::find_by_id(self.session.profile.id).one(db).await?;

    Ok(pref.map(|x| x.data).unwrap_or_else(|| json!({})))
  }

  pub async fn update_prefs(&self, data: serde_json::Value) -> Result<(), SumidaError> {
    use entity::user_prefs::ActiveModel;

    let db = self.state.db();
    let user_id = self.session.profile.id;
    let pref = UserPrefs::find_by_id(user_id).one(db).await?;
    let mut am = ActiveModel {
      user_id: Set(user_id),
      data:    Set(data),
    };

    if pref.is_some() {
      am.user_id = Unchanged(user_id);
    }

    am.save(db).await?;

    Ok(())
  }
}
