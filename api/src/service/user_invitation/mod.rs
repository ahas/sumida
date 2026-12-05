pub mod dto;

use chrono::{Duration, Utc};
use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::*;
use sea_orm::{
  ColumnTrait,
  ConnectionTrait,
  DbErr,
  DeleteResult,
  EntityTrait,
  PaginatorTrait,
  QueryFilter,
  QuerySelect,
  Select,
  TransactionTrait,
};
use uuid::Uuid;

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace user_invitation service = user_invitation` in
/// `schema.sz`).
const RESOURCE: &str = "user_invitation";

pub struct UserInvitationService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> UserInvitationService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  /// The row scope is the one `user_invitation#view` predicate: whoever can see the invitee can see
  /// the invitation (`invitee->view`).
  fn select(&self, query: Select<UserInvitations>) -> Result<Select<UserInvitations>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), query)?)
  }

  pub async fn upsert<C>(user_id: i32, uuid: Uuid, db: &C) -> Result<(), DbErr>
  where
    C: ConnectionTrait,
  {
    let active_model = entity::user_invitations::ActiveModel {
      user_id: Set(user_id),
      uuid: Set(uuid),
      expires_at: Set(Utc::now() + Duration::days(30)),
      ..Default::default()
    };

    let exists = UserInvitations::find_by_id(uuid).count(db).await? > 0;

    if exists {
      UserInvitations::update(active_model).exec(db).await?;
    } else {
      UserInvitations::insert(active_model).exec(db).await?;
    }

    Ok(())
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `UserInvitationFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: UserInvitationFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<UserInvitationListItem>, u64), SumidaError> {
    use entity::user_invitations::Column;

    let db = self.state.db();
    let mut query =
      conditions.apply::<UserInvitationFilter, _>(filter.apply(self.select(UserInvitations::find())?))?;
    let count = query.clone().select_only().column(Column::Uuid).count(db).await?;

    query = pagination.order_by_schema::<UserInvitationFilter, _>(query);
    query = pagination.paginate(query);

    let mut items = query.into_model::<UserInvitationListItem>().all(db).await?;
    if !Authz::is_superuser(&self.subject(), db).await? {
      for item in &mut items {
        item.uuid = None;
      }
    }

    Ok((items, count))
  }

  pub async fn get(&self, uuid: Uuid) -> Result<Option<GetUserInvitation>, SumidaError> {
    let txn = self.state.db().begin().await?;
    let item = self
      .select(UserInvitations::find_by_id(uuid))?
      .filter(entity::user_invitations::Column::ExpiresAt.gt(Utc::now()))
      .into_model::<GetUserInvitation>()
      .one(&txn)
      .await?;
    txn.commit().await?;

    Ok(item)
  }

  pub async fn create(&self, user_id: i32) -> Result<entity::user_invitations::Model, SumidaError> {
    let txn = self.state.db().begin().await?;

    let uuid = Uuid::new_v4();
    let expires_at = Utc::now() + Duration::days(30);

    let active_model = entity::user_invitations::ActiveModel {
      user_id: Set(user_id),
      uuid: Set(uuid),
      expires_at: Set(expires_at),
      ..Default::default()
    };

    UserInvitations::insert(active_model).exec(&txn).await?;
    let result = UserInvitations::find_by_id(uuid)
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("UserInvitation".to_owned(), uuid.to_string()));

    txn.commit().await?;

    result
  }

  pub async fn update(&self, user_id: i32) -> Result<entity::user_invitations::Model, SumidaError> {
    let txn = self.state.db().begin().await?;
    let uuid = Uuid::new_v4();
    let expires_at = Utc::now() + Duration::days(30);

    let active_model = entity::user_invitations::ActiveModel {
      user_id: Unchanged(user_id),
      uuid: Set(uuid),
      expires_at: Set(expires_at),
      ..Default::default()
    };

    UserInvitations::update(active_model).exec(&txn).await?;

    let result = UserInvitations::find_by_id(uuid)
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("UserInvitation".to_owned(), uuid.to_string()));

    txn.commit().await?;

    result
  }

  pub async fn delete(&self, uuid: Uuid) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, uuid, "remove", &self.subject(), &txn).await?;

    let result = UserInvitations::delete_by_id(uuid).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }
}
