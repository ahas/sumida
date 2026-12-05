pub mod dto;

use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::{
  ConnectionTrait,
  DeleteResult,
  EntityTrait,
  InsertResult,
  IntoActiveModel,
  PaginatorTrait,
  QuerySelect,
  Select,
  Set,
  TransactionTrait,
};

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::authz::write::{SubjectKey, TupleFilter};
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace organization service = organization` in `schema.sz`).
const RESOURCE: &str = "organization";

pub struct OrganizationService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> OrganizationService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  /// The row scope is the one `organization#view` predicate: the members (`member`) and the managers of
  /// parent organizations (`manager^`) stand together in a single line of the rules.
  fn select(&self, query: Select<Organizations>) -> Result<Select<Organizations>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), query)?)
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `OrganizationFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: OrganizationFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<OrganizationListItem>, u64), SumidaError> {
    use entity::organizations::Column;

    let db = self.state.db();
    let mut query =
      conditions.apply::<OrganizationFilter, _>(filter.apply(self.select(Organizations::find())?))?;
    let count = query.clone().select_only().column(Column::Id).count(db).await?;

    query = pagination.order_by_schema::<OrganizationFilter, _>(query);
    query = pagination.paginate(query);

    let items = query.into_model::<OrganizationListItem>().all(db).await?;

    Ok((items, count))
  }

  pub async fn get(&self, id: i32) -> Result<Option<GetOrganization>, SumidaError> {
    Ok(
      self
        .select(Organizations::find_by_id(id))?
        .into_model::<GetOrganization>()
        .one(self.state.db())
        .await?,
    )
  }

  /// Placing an organization under a parent hands it to that parent's managers, and detaching it from
  /// a parent takes it away from them. So either way only someone who can edit that parent may do it
  /// (`organization:<parent>#edit`).
  async fn may_place_under<C: ConnectionTrait>(
    &self,
    parent_id: Option<i32>,
    db: &C,
  ) -> Result<(), SumidaError> {
    match parent_id {
      Some(parent_id) => Authz::try_check(RESOURCE, parent_id, "edit", &self.subject(), db).await,
      None => Ok(()),
    }
  }

  pub async fn create(
    &self,
    data: CreateOrganization,
  ) -> Result<InsertResult<entity::organizations::ActiveModel>, SumidaError> {
    let db = self.state.db();

    // The server picks the id. Reusing a deleted organization's id would inherit the grants left on it.
    if data.id.is_some() && !Authz::is_superuser(&self.subject(), db).await? {
      return Err(SumidaError::NoAccessPermission);
    }
    let parent_id: Option<i32> = data.parent_id.clone().into();
    self.may_place_under(parent_id, db).await?;

    Ok(Organizations::insert(data.into_active_model()).exec(db).await?)
  }

  pub async fn update(
    &self,
    id: i32,
    data: UpdateOrganization,
  ) -> Result<entity::organizations::Model, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "edit", &self.subject(), &txn).await?;

    let mut model = data.into_active_model();
    model.id = Set(id);

    // Changing the parent changes what the managers above reach. Asking about both the old and the new
    // parent keeps a sub-organization's manager from pulling it out of upper management or moving it
    // into another tree.
    if let Set(parent_id) = &model.parent_id {
      let Some(current) = Organizations::find_by_id(id).one(&txn).await? else {
        return Err(SumidaError::NoData("Organization".to_owned(), id.to_string()));
      };
      if current.parent_id != *parent_id {
        self.may_place_under(current.parent_id, &txn).await?;
        self.may_place_under(*parent_id, &txn).await?;
      }
    }

    let result = Organizations::update(model).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn delete(&self, id: i32) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "remove", &self.subject(), &txn).await?;

    // When an organization goes, the grants left on its member set and the grants on it go with it.
    // Left behind, an organization recreated with the same id would inherit them.
    Authz::revoke_all_of(&SubjectKey::userset(RESOURCE, &id.to_string(), "member"), &txn).await?;
    Authz::revoke_unchecked(TupleFilter::object(RESOURCE, &id.to_string()), &txn).await?;

    let result = Organizations::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }
}
