pub mod dto;

use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::*;
use sea_orm::{
  DeleteResult,
  EntityTrait,
  InsertResult,
  IntoActiveModel,
  PaginatorTrait,
  QuerySelect,
  Select,
  TransactionTrait,
};

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::authz::write::{SubjectKey, TupleFilter};
use crate::service::grants::{from_service_grants, to_service_grants};
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace role service = role` in `schema.sz`).
const RESOURCE: &str = "role";

pub struct RoleService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> RoleService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  /// The subject key when a role appears on the side that **receives** a grant.
  ///
  /// Granting to a role means "to every member of this role", so it is a userset.
  /// Written as the terminal subject `role:<id>`, it would reach nobody.
  fn holder(id: i32) -> SubjectKey {
    SubjectKey::userset("role", &id.to_string(), "member")
  }

  /// A role is a global setting: it has no creator and no organization, so `role#view` opens only
  /// through an explicit `admin` grant or `service:role->operate_read`.
  fn select(&self, query: Select<Roles>) -> Result<Select<Roles>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), query)?)
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `RoleFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: RoleFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<RoleListItem>, u64), SumidaError> {
    use entity::roles::Column;

    let db = self.state.db();
    let mut query = conditions.apply::<RoleFilter, _>(filter.apply(self.select(Roles::find())?))?;
    let count = query.clone().select_only().column(Column::Id).count(db).await?;

    query = pagination.order_by_schema::<RoleFilter, _>(query);
    query = pagination.paginate(query);

    let items = query.into_model::<RoleListItem>().all(db).await?;

    Ok((items, count))
  }

  pub async fn get(&self, id: i32) -> Result<Option<GetRole>, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "view", &self.subject(), &txn).await?;

    let Some(mut role) = Roles::find_by_id(id).into_model::<GetRole>().one(&txn).await? else {
      return Ok(None);
    };

    // The route gates this role holds, in the very shape the form reads and sends back.
    let held = SubjectSet::from_parts(vec![Self::holder(id).key()], Vec::new());
    role.access_policies = from_service_grants(Authz::service_grants(&held, &txn).await?);
    let role = Some(role);
    txn.commit().await?;

    Ok(role)
  }

  pub async fn create(
    &self,
    data: CreateRole,
  ) -> Result<InsertResult<entity::roles::ActiveModel>, SumidaError> {
    let txn = self.state.db().begin().await?;
    // The permission check happens inside `replace_service_grants`, per namespace, as
    // `service:<namespace>#grant`. A check that refuses only wildcards is not enough: hanging a
    // concrete permission the caller does not hold onto a role would pass straight through.
    let grants = to_service_grants(&data.access_policies)?;
    let model = data.into_active_model();
    // An id is the server's to choose unless a platform administrator names it: grants on a removed
    // role's id would pass to a role opened under it.
    if matches!(model.id, Set(_)) && !Authz::is_superuser(&self.subject(), &txn).await? {
      return Err(SumidaError::NoAccessPermission);
    }
    let result = Roles::insert(model).exec(&txn).await?;
    Authz::replace_service_grants(&Self::holder(result.last_insert_id), &grants, &self.subject(), &txn)
      .await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn update(&self, id: i32, data: UpdateRole) -> Result<entity::roles::Model, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "edit", &self.subject(), &txn).await?;

    if let Some(user_aps) = data.access_policies.clone() {
      let grants = to_service_grants(&user_aps)?;
      Authz::replace_service_grants(&Self::holder(id), &grants, &self.subject(), &txn).await?;
    }

    let mut model = data.into_active_model();
    model.id = Set(id);

    let result = Roles::update(model).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn delete(&self, id: i32) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "remove", &self.subject(), &txn).await?;

    // When a role goes, every grant left on it goes too. Not asking `#grant` again per object is
    // intended: otherwise nobody but the top administrator could delete a role.
    Authz::revoke_all_of(&Self::holder(id), &txn).await?;
    // And every grant on it, for the same reason: a role opened later under the same id would
    // otherwise come with them.
    Authz::revoke_unchecked(TupleFilter::object(RESOURCE, &id.to_string()), &txn).await?;
    let result = Roles::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }
}
