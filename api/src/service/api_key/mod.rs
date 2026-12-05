pub mod dto;

use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::Unchanged;
use sea_orm::prelude::Expr;
use sea_orm::sea_query::{Alias, Asterisk};
use sea_orm::{
  DbErr,
  DeleteResult,
  EntityTrait,
  IntoActiveModel,
  JoinType,
  PaginatorTrait,
  QuerySelect,
  RelationTrait,
  Select,
  Set,
  SqlErr,
  TransactionTrait,
};

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::authz::write::SubjectKey;
use crate::service::grants::{from_service_grants, to_service_grants};
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace api_key service = api_key` in `schema.sz`).
const RESOURCE: &str = "api_key";

/// Converts an API key into a hash for storage and lookup. The plaintext is exposed only once at issuance; the DB keeps only the hash.
/// (Prevents key reuse on a DB leak. Must use the same algorithm as the migration's conversion logic.)
pub fn hash_api_key(key: &str) -> String {
  blake3::hash(key.as_bytes()).to_hex().to_string()
}

pub struct ApiKeyService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> ApiKeyService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    ApiKeyService { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  /// The subject key when a key appears on the side that **receives** a grant. A key is always
  /// pointed to by its hash, never by its value.
  fn holder(key_hash: &str) -> SubjectKey {
    SubjectKey::apikey(key_hash)
  }

  /// The holder join every read of this resource is built on.
  ///
  /// Inner, because `api_keys.user_id` is `NOT NULL` and cascades from `users`: a key without a
  /// holder is a row the schema does not admit, and a payload that carried an absent holder would
  /// promise callers a shape the constraint says cannot occur. Left-joining it instead lets such a
  /// row reach a projection with no place to put the missing holder, and one unadmittable row then
  /// takes the whole page down. Here it is simply not among the rows.
  fn default_query_with(query: Select<ApiKeys>) -> Select<ApiKeys> {
    let user_alias = Alias::new("user");
    let col_id = Expr::col((user_alias.clone(), "id"));
    let col_username = Expr::col((user_alias.clone(), "username"));
    let col_full_name = Expr::col((user_alias.clone(), "full_name"));

    query
      .expr(Expr::col((entity::api_keys::Entity, Asterisk)))
      .expr_as(col_id, "user_id")
      .expr_as(col_username.clone(), "user_username")
      .expr_as(col_full_name.clone(), "user_full_name")
      .join_as(JoinType::InnerJoin, entity::api_keys::Relation::User.def(), user_alias.clone())
  }

  /// The row scope is the one `api_key#view` predicate: the key's owner and the organizations managing
  /// that person stand together in a single line of the rules.
  fn select(&self, query: Select<ApiKeys>) -> Result<Select<ApiKeys>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), Self::default_query_with(query))?)
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `ApiKeyFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: ApiKeyFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<ApiKeyListItem>, u64), SumidaError> {
    use entity::api_keys::Column;

    let db = self.state.db();

    let mut query = conditions.apply::<ApiKeyFilter, _>(filter.apply(self.select(ApiKeys::find())?))?;
    let count = query.clone().select_only().column(Column::Key).count(db).await?;

    query = pagination.order_by_schema::<ApiKeyFilter, _>(query);
    query = pagination.paginate(query);

    let items = query.into_model::<ApiKeyListItem>().all(db).await?;

    Ok((items, count))
  }

  pub async fn get(&self, key: &str) -> Result<Option<GetApiKey>, SumidaError> {
    let txn = self.state.db().begin().await?;

    let Some(mut api_key) =
      self.select(ApiKeys::find_by_id(key))?.into_model::<GetApiKey>().one(&txn).await?
    else {
      return Ok(None);
    };

    if api_key.is_secured {
      // The route gates the secure key holds, in the very shape the form reads and sends back.
      let held = SubjectSet::from_parts(vec![Self::holder(key).key()], Vec::new());
      api_key.access_policies = Some(from_service_grants(Authz::service_grants(&held, &txn).await?));
    }

    txn.commit().await?;

    Ok(Some(api_key))
  }

  fn is_unique_violation(err: &DbErr) -> bool {
    matches!(err.sql_err(), Some(SqlErr::UniqueConstraintViolation(_)))
  }

  /// Issues a new API key. The plaintext key is exposed **only once, via this return value**, and the DB stores only the hash.
  /// Policies (access_policies) are also bound to the hash identifier (`api:<hash>`) (looked up by hash on verify).
  pub async fn create(&self, data: CreateApiKey) -> Result<String, SumidaError> {
    // Authenticating with an issued key makes the session inherit the key owner's permissions as they
    // are (layer::user_guard::verify_api_key), so allowing issuance in another's name would let the
    // `api_key:create` permission alone take over that account. Rather than silently overwrite it with
    // the session user, refuse, so the caller learns the request was wrong.
    //
    // Whether the caller is an administrator is asked of the rules, not a session field. A request made
    // with a secure key carries its owner's `is_admin` in the session but not the owner's permissions.
    let db = self.state.db();
    if data.user_id != self.session.profile.id && !Authz::is_superuser(&self.subject(), db).await? {
      return Err(SumidaError::NoAccessPermission);
    }
    // A secure key holds only what it was given. If such a key issued a non-secure key, that key would
    // expand to the owner's whole identity, so a request made with a secure key issues only secure keys.
    if self.session.profile.api_key.is_some() && !data.is_secured.0.unwrap_or_default() {
      return Err(SumidaError::NoAccessPermission);
    }

    loop {
      let txn = self.state.db().begin().await?;
      let plaintext = match crate::util::random::generate_url_safe_string(64) {
        Ok(v) => v,
        _ => {
          continue;
        }
      };
      let key_hash = hash_api_key(&plaintext);
      // Identifying prefix (first 8 chars of the plaintext). Not a secret; for display in the list UI.
      let key_prefix: String = plaintext.chars().take(8).collect();

      let user_aps =
        if data.is_secured.0.unwrap_or_default() { data.access_policies.clone() } else { None };
      let mut active_model = data.clone().into_active_model();
      active_model.key = Set(key_hash.clone());
      active_model.key_prefix = Set(Some(key_prefix));

      match ApiKeys::insert(active_model).exec(&txn).await {
        Ok(_) => {
          if let Some(user_aps) = user_aps {
            // The permission check happens inside `replace_service_grants`, per namespace, as
            // `service:<namespace>#grant`.
            let grants = to_service_grants(&user_aps)?;
            Authz::replace_service_grants(&Self::holder(&key_hash), &grants, &self.subject(), &txn).await?;
          }

          txn.commit().await?;
          // The plaintext is returned only here (not retrievable afterwards).
          return Ok(plaintext);
        }
        Err(err) if Self::is_unique_violation(&err) => {
          txn.rollback().await?;
          continue;
        }
        Err(err) => {
          txn.rollback().await?;
          return Err(err.into());
        }
      }
    }
  }

  pub async fn update(
    &self,
    key: &str,
    data: UpdateApiKey,
  ) -> Result<entity::api_keys::Model, SumidaError> {
    let txn = self.state.db().begin().await?;

    Authz::try_check(RESOURCE, key, "edit", &self.subject(), &txn).await?;
    // Unsecuring a key makes it its owner, with everything the owner holds. A request on a secured
    // key cannot do that, just as it cannot issue an unsecured key.
    if data.is_secured.0 == Some(false) && self.session.profile.api_key.is_some() {
      return Err(SumidaError::NoAccessPermission);
    }

    let user_aps = if data.is_secured.0.unwrap_or_default() { data.access_policies.clone() } else { None };

    if let Some(user_aps) = user_aps {
      let grants = to_service_grants(&user_aps)?;
      Authz::replace_service_grants(&Self::holder(key), &grants, &self.subject(), &txn).await?;
    }

    let mut model = data.into_active_model();
    model.key = Unchanged(key.to_string());

    let result = ApiKeys::update(model).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn delete(&self, key: &str) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, key, "remove", &self.subject(), &txn).await?;
    // When a key goes, every grant left on it goes too. Left behind, a new key issued with the same hash
    // would inherit the old grants.
    Authz::revoke_all_of(&Self::holder(key), &txn).await?;

    let result = ApiKeys::delete_by_id(key).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  // hash_api_key (M-2): deterministic, 64-char hex, and different inputs yield different hashes
  #[test]
  fn hash_is_deterministic_hex64() {
    let h1 = hash_api_key("super-secret-key");
    let h2 = hash_api_key("super-secret-key");
    assert_eq!(h1, h2);
    assert_eq!(h1.len(), 64);
    assert!(h1.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_ne!(hash_api_key("key-a"), hash_api_key("key-b"));
  }
}
