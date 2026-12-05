pub mod dto;

use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::Set;
use sea_orm::sea_query::{Asterisk, Expr};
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
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace board_group service = board_group` in `schema.sz`).
const RESOURCE: &str = "board_group";

pub struct BoardGroupService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> BoardGroupService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  fn default_query_with(query: Select<BoardGroups>) -> Select<BoardGroups> {
    query.select_only().expr(Expr::col((BoardGroups, Asterisk)))
  }

  /// The row scope is the one `board_group#view` predicate: the parent group's grants (`viewer^`) and
  /// blocks (`blocked^`) stand together inside the rules.
  fn select(&self, query: Select<BoardGroups>) -> Result<Select<BoardGroups>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), Self::default_query_with(query))?)
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `BoardGroupFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: BoardGroupFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<BoardGroupListItem>, u64), SumidaError> {
    use entity::bps::board_groups::Column;

    let db = self.state.db();
    let mut query =
      conditions.apply::<BoardGroupFilter, _>(filter.apply(self.select(BoardGroups::find())?))?;
    let count = query.clone().select_only().column(Column::Id).count(db).await?;

    query = pagination.order_by_schema::<BoardGroupFilter, _>(query);
    query = pagination.paginate(query);

    let items = query.into_partial_model::<BoardGroupListItem>().all(db).await?;

    Ok((items, count))
  }

  pub async fn get(&self, id: i32) -> Result<Option<GetBoardGroup>, SumidaError> {
    Ok(
      self
        .select(BoardGroups::find_by_id(id))?
        .into_partial_model::<GetBoardGroup>()
        .one(self.state.db())
        .await?,
    )
  }

  pub async fn create(
    &self,
    data: CreateBoardGroup,
  ) -> Result<InsertResult<entity::bps::board_groups::ActiveModel>, SumidaError> {
    Ok(BoardGroups::insert(data.into_active_model()).exec(self.state.db()).await?)
  }

  pub async fn update(
    &self,
    id: i32,
    data: UpdateBoardGroup,
  ) -> Result<entity::bps::board_groups::Model, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "edit", &self.subject(), &txn).await?;

    let mut am = data.into_active_model();
    am.id = Set(id);

    let item = BoardGroups::update(am).exec(&txn).await?;
    txn.commit().await?;

    Ok(item)
  }

  pub async fn delete(&self, id: i32) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    // `board_group` has no `remove`. `own = owner^ | service:board_group->operate_delete` itself
    // means "may delete", so deletion is authorized by `own`.
    Authz::try_check(RESOURCE, id, "own", &self.subject(), &txn).await?;
    let result = BoardGroups::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;
    Ok(result)
  }
}
