pub mod dto;

use chrono::Utc;
use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::Set;
use sea_orm::prelude::DateTimeUtc;
use sea_orm::sea_query::{Alias, Asterisk, Expr, SimpleExpr};
use sea_orm::{
  ColumnTrait,
  Condition,
  ConnectionTrait,
  DeleteResult,
  EntityTrait,
  InsertResult,
  IntoActiveModel,
  JoinType,
  PaginatorTrait,
  QueryFilter,
  QuerySelect,
  QueryTrait,
  RelationTrait,
  Select,
  TransactionTrait,
  UpdateResult,
};

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;

/// The definition this service decides on (`namespace ban service = ban` in `schema.sz`).
const RESOURCE: &str = "ban";

pub struct BanService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> BanService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  pub fn default_query_with(query: Select<Bans>) -> Select<Bans> {
    let user_alias = Alias::new("u");
    let created_by_alias = Alias::new("c");

    query
      .select_only()
      .expr(Expr::col((Bans, Asterisk)))
      .join_as(JoinType::LeftJoin, BansRelation::User.def(), user_alias.clone())
      .join_as(JoinType::LeftJoin, BansRelation::CreatedUser.def(), created_by_alias.clone())
  }

  /// The row scope attaches as the one `ban#view` predicate: whoever can see the target user and the
  /// one who issued the ban stand together in a single line of the rules.
  fn select(&self, query: Select<Bans>) -> Result<Select<Bans>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), Self::default_query_with(query))?)
  }

  /// The condition of an active ban: not lifted and not expired. The `is_banned` flag and lifting read
  /// the same condition, so a row with `lifted_at` set drops out of the flag at once.
  fn active_at(now: DateTimeUtc) -> Condition {
    Condition::all() //
      .add(BansColumn::LiftedAt.is_null())
      .add(Condition::any().add(BansColumn::ExpiresAt.is_null()).add(BansColumn::ExpiresAt.gt(now)))
  }

  pub fn exists_expr() -> SimpleExpr {
    Expr::exists(
      Bans::find()
        .select_only()
        .expr(Expr::val(1))
        .filter(Expr::col(BansColumn::UserId).eq(Expr::col((Users, entity::users::Column::Id))))
        .filter(Self::active_at(Utc::now()))
        .limit(1)
        .into_query(),
    )
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `BanFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: BanFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<BanListItem>, u64), SumidaError> {
    let txn = self.state.db().begin().await?;

    let mut query = conditions.apply::<BanFilter, _>(filter.apply(self.select(Bans::find())?))?;

    let count = query.clone().select_only().column(BansColumn::Id).count(&txn).await?;

    query = pagination.order_by_schema::<BanFilter, _>(query);
    query = pagination.paginate(query);

    let items = query.into_partial_model::<BanListItem>().all(&txn).await?;
    txn.commit().await?;

    Ok((items, count))
  }

  pub async fn get(&self, id: i32) -> Result<Option<GetBan>, SumidaError> {
    let txn = self.state.db().begin().await?;
    let item = self
      .select(Bans::find_by_id(id))?
      .select_only()
      .expr(Expr::col((Bans, Asterisk)))
      .join_as(JoinType::LeftJoin, BansRelation::User.def(), Alias::new("u"))
      .join_as(JoinType::LeftJoin, BansRelation::CreatedUser.def(), Alias::new("b"))
      .into_partial_model::<GetBan>()
      .one(&txn)
      .await?;
    txn.commit().await?;

    Ok(item)
  }

  /// The permission over what the ban targets.
  ///
  /// A ban targeting an account is written by whoever can edit that account (`sumida_user:<id>#edit`),
  /// so it cannot cross organization boundaries. A ban targeting no account stops everyone entering
  /// from that environment, so only the ban namespace's operating grade (`service:ban#<operate>`) may
  /// write it. And a ban targeting nothing at all, a row with both account and address empty, would
  /// catch every request and lock the whole installation, so nobody may write it.
  async fn may_target<C: ConnectionTrait>(
    &self,
    user_id: Option<i32>,
    ip_address: Option<&str>,
    operate: &str,
    db: &C,
  ) -> Result<(), SumidaError> {
    let names_an_address = ip_address.is_some_and(|ip| !ip.trim().is_empty() && ip.trim() != "*");
    if user_id.is_none() && !names_an_address {
      return Err(SumidaError::BadRequest(
        "a ban must name an account or an address; one that names neither shuts everybody out".to_owned(),
      ));
    }

    let subject = self.subject();
    if let Some(user_id) = user_id
      && let Some(user) = entity::users::Entity::find_by_id(user_id).one(db).await?
    {
      crate::service::user::ensure_reachable(&subject, &user, db).await?;
    }
    if Authz::check_object("service", "ban", operate, &subject, db).await? {
      return Ok(());
    }

    match user_id {
      Some(user_id) => Authz::try_check("sumida_user", user_id, "edit", &subject, db).await,
      None => Err(SumidaError::NoAccessPermission),
    }
  }

  /// The account that issued the ban. Empty without a session (a ban the system writes).
  fn author(&self) -> Option<i32> {
    self.session.profile.get_id()
  }

  pub async fn create(&self, data: CreateBan) -> Result<InsertResult<BansActiveModel>, SumidaError> {
    let db = self.state.db();
    let user_id: Option<i32> = data.user_id.clone().into();
    let ip_address: Option<String> = data.ip_address.clone().into();
    self.may_target(user_id, ip_address.as_deref(), "operate_create", db).await?;

    let mut active_model = data.into_active_model();
    active_model.created_by = Set(self.author());
    let result = Bans::insert(active_model).exec(db).await?;

    Ok(result)
  }

  pub async fn create_by_user_id(
    &self,
    data: BanSettings,
    user_id: i32,
  ) -> Result<InsertResult<BansActiveModel>, SumidaError> {
    let db = self.state.db();
    self.may_target(Some(user_id), None, "operate_create", db).await?;

    let mut active_model = data.into_active_model();
    active_model.user_id = Set(Some(user_id));
    active_model.created_by = Set(self.author());
    let result = Bans::insert(active_model).exec(db).await?;

    Ok(result)
  }

  /// Lifts every active ban on the user. The ban history is itself a record, so rows are not deleted;
  /// only `lifted_at` is set. With no ban to lift, nothing changes and the answer is success.
  pub async fn lift_by_user_id(&self, user_id: i32) -> Result<UpdateResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    let now = Utc::now();

    let ids: Vec<i32> = Bans::find()
      .select_only()
      .column(BansColumn::Id)
      .filter(BansColumn::UserId.eq(user_id))
      .filter(Self::active_at(now))
      .into_tuple()
      .all(&txn)
      .await?;

    if ids.is_empty() {
      txn.commit().await?;
      return Ok(UpdateResult { rows_affected: 0 });
    }

    // Lifting is a write too, so it asks the same row scope as update/delete beside it: `ban#edit` per ban.
    for id in &ids {
      Authz::try_check(RESOURCE, *id, "edit", &self.subject(), &txn).await?;
    }

    let result = Bans::update_many()
      .col_expr(BansColumn::LiftedAt, Expr::value(now))
      .filter(BansColumn::Id.is_in(ids))
      .exec(&txn)
      .await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn update(&self, id: i32, data: UpdateBan) -> Result<BansModel, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "edit", &self.subject(), &txn).await?;

    let mut active_model = data.into_active_model();
    active_model.id = Set(id);

    // The permission over the current target is not enough: asking about the target after the change
    // too keeps a ban on an account I manage from being turned onto someone else's account.
    let Some(current) = Bans::find_by_id(id).one(&txn).await? else {
      return Err(SumidaError::NoData("Ban".to_owned(), id.to_string()));
    };
    let user_id = match &active_model.user_id {
      Set(user_id) => *user_id,
      _ => current.user_id,
    };
    let ip_address = match &active_model.ip_address {
      Set(ip_address) => ip_address.clone(),
      _ => current.ip_address.clone(),
    };
    self.may_target(user_id, ip_address.as_deref(), "operate_update", &txn).await?;

    let result = Bans::update(active_model).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }

  pub async fn delete(&self, id: i32) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    Authz::try_check(RESOURCE, id, "remove", &self.subject(), &txn).await?;

    let result = Bans::delete_by_id(id).exec(&txn).await?;
    txn.commit().await?;

    Ok(result)
  }
}
