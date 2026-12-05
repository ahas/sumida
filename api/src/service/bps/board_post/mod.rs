pub mod dto;
pub mod util;

use std::collections::HashMap;

use entity::bps::board_posts::{BoardPostKind, BoardPostStatus};
use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::{NotSet, Set};
use sea_orm::sea_query::Expr;
use sea_orm::{
  ColumnTrait,
  ConnectionTrait,
  EntityTrait,
  FromQueryResult,
  InsertResult,
  IntoActiveModel,
  Order,
  PaginatorTrait,
  QueryFilter,
  QueryOrder,
  QuerySelect,
  RelationTrait,
  Select,
  TransactionTrait,
};
use sea_orm_crud::Nullable;

use self::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::service::auth::helper::verify_password;
use crate::util::filter::ConditionQuery;
use crate::util::pagination::{List, Pagination};
use crate::util::user::hash_password;

/// The definition this service decides on (`namespace board_post service = board_post` in `schema.sz`).
const RESOURCE: &str = "board_post";

/// What a kind's list projects for the reply subtree it carries under each item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplySubtree {
  /// The same columns the list itself projects — the body stays out of the snippet.
  WithoutContent,
  /// The body column too, because this kind is read in place rather than opened.
  WithContent,
}

/// A kind answers for the shape of its own list, so adding a kind is a variant answering here
/// rather than another branch appearing at every call site.
pub trait BoardPostKindListing {
  /// The reply subtree a list of this kind loads under each item, or `None` when it loads none.
  fn reply_subtree(&self) -> Option<ReplySubtree>;
}

impl BoardPostKindListing for BoardPostKind {
  fn reply_subtree(&self) -> Option<ReplySubtree> {
    match self {
      // A notice stands alone. Nothing hangs under it, and a versioned board's archived revisions
      // share its kind and parent, so loading a subtree here would surface them as replies.
      BoardPostKind::Notice => None,
      BoardPostKind::Article | BoardPostKind::Reply => Some(ReplySubtree::WithoutContent),
      BoardPostKind::Comment => Some(ReplySubtree::WithContent),
    }
  }
}

pub struct BoardPostService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> BoardPostService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    Self { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  /// Whether the caller is a platform administrator. It asks the rules (`platform:root#superuser`),
  /// not the session's `is_admin`: a request made with a secure API key carries its owner's `is_admin`
  /// in the session but does not hold the owner's permissions.
  async fn is_superuser<C: ConnectionTrait>(&self, db: &C) -> Result<bool, SumidaError> {
    Ok(Authz::is_superuser(&self.subject(), db).await?)
  }

  fn default_query_with(query: Select<BoardPosts>) -> Select<BoardPosts> {
    use sea_orm::JoinType::LeftJoin;

    query
      .select_only()
      // BoardPostCommon
      .column_as(BoardPostsColumn::Id, "id")
      .column_as(BoardPostsColumn::ParentId, "parent_id")
      .column_as(BoardPostsColumn::Title, "title")
      .column_as(BoardPostsColumn::Kind, "kind")
      .column_as(BoardPostsColumn::Status, "status")
      .column_as(BoardPostsColumn::ContentType, "content_type")
      .column_as(BoardPostsColumn::ContentVisibility, "content_visibility")
      .column_as(BoardPostsColumn::CompressionType, "compression_type")
      .column_as(BoardPostsColumn::Revision, "reivision")
      .column_as(BoardPostsColumn::Tags, "tags")
      .column_as(BoardPostsColumn::PublishedAt, "published_at")
      .column_as(BoardPostsColumn::ScheduledAt, "scheduled_at")
      .column_as(BoardPostsColumn::CreatedAt, "created_at")
      .column_as(BoardPostsColumn::UpdatedAt, "updated_at")
      // BoardPostUser
      .column_as(UsersColumn::Id, "user_id")
      .column_as(UsersColumn::Username, "user_username")
      .column_as(UsersColumn::FullName, "user_full_name")
      // BoardPostBoard
      .column_as(BoardsColumn::Id, "board_id")
      .column_as(BoardsColumn::Name, "board_name")
      .column_as(BoardsColumn::GroupId, "board_group_id")
      // BoardPostTopic
      .column_as(BoardTopicsColumn::Id, "topic_id")
      .column_as(BoardTopicsColumn::Name, "topic_name")
      // Joins
      .join(LeftJoin, BoardPostsRelation::User.def())
      .join(LeftJoin, BoardPostsRelation::Board.def())
      .join(LeftJoin, BoardPostsRelation::Topic.def())
      .join(LeftJoin, BoardsRelation::Group.def())
      // Soft-deleted posts — and posts under a soft-deleted board — are never returned.
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .filter(BoardsColumn::DeletedAt.is_null())
  }

  /// The row scope is the one `board_post#view` predicate: the author (`author`, derived from
  /// `board_posts.user_id`), the board's view permission (`board->view`, which holds the intersection
  /// with the group), and the subtraction of blocks (`blocked`) all stand inside it.
  ///
  /// The intersection of group and board lives in the rules (`board#edit`'s
  /// `group->edit & editor_or_own_here`). Nothing is assembled on the caller's side, so there is no
  /// place for the next caller to leave a term out.
  fn select(&self, query: Select<BoardPosts>) -> Result<Select<BoardPosts>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), Self::default_query_with(query))?)
  }

  /// The sort key resolves from the field list `BoardPostFilter` declares: not a hand-written match but
  /// the very list `/board-posts/filters` publishes, so what the client was told and what the server
  /// really sorts by cannot differ. A key not in the declaration falls back to the default sort.
  fn apply_pagination(&self, query: Select<BoardPosts>, pagination: Pagination) -> Select<BoardPosts> {
    pagination.paginate(pagination.order_by_schema::<BoardPostFilter, _>(query))
  }

  pub async fn list(
    &self,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    let db = self.state.db();
    let mut query = self.get_list_query(filter, &conditions).await?;
    let count = query.clone().count(db).await?;

    query = self.apply_pagination(query, pagination);

    let items = query.into_model::<BoardPostListItem>().all(db).await?;

    Ok(List::new(items, count))
  }

  /// The list query: the read scope first, the flat parameters inside it, and the condition tree
  /// added last as one more conjunct. Every list path shares it, so what narrows one narrows all
  /// five and the count is taken from the same query.
  pub async fn get_list_query(
    &self,
    filter: BoardPostFilter,
    conditions: &ConditionQuery,
  ) -> Result<Select<BoardPosts>, SumidaError> {
    let superuser = self.is_superuser(self.state.db()).await?;
    let search_text = filter.search.clone().unwrap_or_else(|| filter.text.clone().unwrap_or_default());
    let with_snippet = filter.with_snippet;
    let query = util::with_conditional_post_columns(
      self.session.profile.get_id(),
      superuser,
      self.select(BoardPosts::find())?,
    );
    let query = if with_snippet {
      util::with_fts(query, search_text, &filter)
    } else {
      query.column_as(Expr::cust("NULL::tsvector"), "snippet")
    };

    let query = filter.apply(query);

    // Hide posts whose content the requester can't see (title + snippet) — admins exempt.
    let query = if superuser {
      query
    } else {
      query.filter(util::content_visible_filter(self.session.profile.get_id()))
    };

    // Last, and only ever as one more `AND`. An `OR` among the tree's own nodes is a conjunct of
    // this WHERE, never an alternative to the scope above it.
    conditions.apply::<BoardPostFilter, _>(query)
  }

  /// One list body for every kind: the shared list query narrowed to the kind, counted, paginated,
  /// and — when the kind carries one — the reply subtree loaded and attached under each item.
  /// The kind is the only thing that varies, and it answers for the variation itself.
  pub async fn list_by_kind(
    &self,
    kind: BoardPostKind,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    let db = self.state.db();
    let mut query = self
      .get_list_query(filter, &conditions)
      .await?
      .filter(BoardPostsColumn::Kind.eq(kind.clone()));

    let count = query.clone().count(db).await?;

    query = self.apply_pagination(query, pagination);

    let mut items = query.into_model::<BoardPostListItem>().all(db).await?;

    if let Some(subtree) = kind.reply_subtree()
      && !items.is_empty()
    {
      let item_ids = items.iter().map(|x| x.common.id).collect::<Vec<_>>();
      // The subtree starts from the same read scope as the list; only the body column is in
      // question, and the kind is what says whether it belongs there.
      let query = self.select(BoardPosts::find())?;
      let query = match subtree {
        ReplySubtree::WithoutContent => query,
        ReplySubtree::WithContent => query.column_as(BoardPostsColumn::Content, "content"),
      };
      let mut replies_by_parent = self.load_replies_tree(query, &item_ids, kind, db).await?;

      self.attach_list_item_replies(&mut items, &mut replies_by_parent);
    }

    Ok(List::new(items, count))
  }

  pub async fn get_notices(
    &self,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    self.list_by_kind(BoardPostKind::Notice, filter, conditions, pagination).await
  }

  pub async fn get_articles(
    &self,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    self.list_by_kind(BoardPostKind::Article, filter, conditions, pagination).await
  }

  pub async fn get_comments(
    &self,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    self.list_by_kind(BoardPostKind::Comment, filter, conditions, pagination).await
  }

  pub async fn get_replies(
    &self,
    filter: BoardPostFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<List<BoardPostListItem>, SumidaError> {
    self.list_by_kind(BoardPostKind::Reply, filter, conditions, pagination).await
  }

  pub async fn get(&self, id: i32) -> Result<Option<GetBoardPost>, SumidaError> {
    let txn = self.state.db().begin().await?;

    // Per-board read permission + existence: the AP-filtered query yields None when access is denied.
    let post = util::with_conditional_post_columns(
      self.session.profile.get_id(),
      self.is_superuser(&txn).await?,
      self.select(BoardPosts::find())?.column_as(BoardPostsColumn::Content, "content"),
    )
    .filter(BoardPostsColumn::Id.eq(id))
    .into_model::<GetBoardPost>()
    .one(&txn)
    .await?;

    let Some(post) = post else {
      return Ok(None);
    };

    // Password + content-visibility gate, mirroring `view`. `get` carries no password input, so a
    // password-protected post is only reachable here by its author or an admin.
    let Some(model) = BoardPosts::find_by_id(id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(&txn)
      .await?
    else {
      return Ok(None);
    };
    self.guard_post_read(&model, None, &txn).await?;

    // Load attached files together
    let post = util::load_attached_files(Some(post), id, &txn).await?;

    txn.commit().await?;

    Ok(post)
  }

  /// Password + content-visibility gate shared by `get` and `view`.
  /// A password-protected post requires the matching password unless the requester is the author or an admin;
  /// content visibility (board config overriding the post when stricter) is then enforced via [`util::check_post_visible`].
  pub(crate) async fn guard_post_read<C: ConnectionTrait>(
    &self,
    post: &BoardPostsModel,
    password: Option<&str>,
    txn: &C,
  ) -> Result<(), SumidaError> {
    let superuser = self.is_superuser(txn).await?;
    if !superuser && post.password.is_some() {
      let is_author = self.session.profile.is_authorized && post.user_id == Some(self.session.profile.id);
      if !is_author {
        let post_password = post.password.as_deref().unwrap_or_default();
        let ok = password.map(|p| verify_password(p, post_password)).unwrap_or(false);
        if !ok {
          return Err(SumidaError::NoAccessPermission);
        }
      }
    }

    let board = Boards::find_by_id(post.board_id)
      .one(txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Board".to_string(), post.board_id.to_string()))?;
    let user_id = if self.session.profile.is_authorized { Some(self.session.profile.id) } else { None };

    if !util::check_post_visible(
      user_id,
      post.user_id,
      superuser,
      board.content_visibility,
      post.content_visibility.clone(),
    )? {
      return Err(SumidaError::NoAccessPermission);
    }

    Ok(())
  }

  pub async fn view(&self, id: i32, dto: ViewBoardPost) -> Result<Option<GetBoardPost>, SumidaError> {
    let txn = self.state.db().begin().await?;

    let board_post_query = util::with_conditional_post_columns(
      self.session.profile.get_id(),
      self.is_superuser(&txn).await?,
      self.select(BoardPosts::find_by_id(id))?.column_as(BoardPostsColumn::Content, "content"),
    );

    // Existence + per-board read permission (the AP-filtered query yields None when access is denied).
    if board_post_query.clone().into_model::<GetBoardPost>().one(&txn).await?.is_none() {
      return Err(SumidaError::NoData("BoardPost".to_string(), id.to_string()));
    }

    // Raw model carries the fields the password + visibility gate needs.
    let Some(post) = BoardPosts::find_by_id(id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(&txn)
      .await?
    else {
      return Err(SumidaError::NoData("BoardPost".to_string(), id.to_string()));
    };

    // Password + content-visibility gate (a missing/wrong password is rejected for protected posts).
    self.guard_post_read(&post, dto.password.as_deref(), &txn).await?;

    // Increase `views` column value
    if self.session.profile.is_authorized {
      util::increase_view_count_if_not_viewed(post.id, post.views, self.session.profile.id, &txn).await?;
    }

    // Get a board post item with files
    let mut post = board_post_query.into_model::<GetBoardPost>().one(&txn).await?;
    post = util::load_attached_files(post, id, &txn).await?;

    if let Some(post) = post {
      let post_ids = [post.common.id];
      let query = self.select(BoardPosts::find())?.column_as(BoardPostsColumn::Content, "content");
      let mut comments =
        self.load_replies_tree(query.clone(), &post_ids, BoardPostKind::Comment, &txn).await?;
      let mut replies = self.load_replies_tree(query, &post_ids, BoardPostKind::Reply, &txn).await?;

      let mut posts = [post];
      self.attach_view_children(&mut posts, &mut comments, &mut replies);

      let Some(mut post) = posts.into_iter().next() else {
        return Ok(None);
      };

      if post.comments.is_none() {
        post.comments = Some(Vec::new());
      }

      if post.replies.is_none() {
        post.replies = Some(Vec::new());
      }

      txn.commit().await?;

      return Ok(Some(post));
    }

    Err(SumidaError::NoData("Post".to_string(), id.to_string()))
  }

  /// List the users who viewed a post, gated by the board's `viewer_visibility`.
  pub async fn list_viewers(
    &self,
    post_id: i32,
    pagination: Pagination,
  ) -> Result<List<BoardPostViewerItem>, SumidaError> {
    use sea_orm::JoinType::LeftJoin;

    let txn = self.state.db().begin().await?;

    let post = BoardPosts::find_by_id(post_id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("BoardPost".to_string(), post_id.to_string()))?;
    let board = Boards::find_by_id(post.board_id)
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Board".to_string(), post.board_id.to_string()))?;

    self.check_viewer_visibility(&post, &board.viewer_visibility, &txn).await?;

    let base = BoardPostViews::find()
      .filter(BoardPostViewsColumn::PostId.eq(post_id))
      .join(LeftJoin, BoardPostViewsRelation::User.def());
    let count = base.clone().count(&txn).await?;

    let items = base
      .select_only()
      .column_as(BoardPostViewsColumn::UserId, "user_id")
      .column_as(UsersColumn::Username, "username")
      .column_as(UsersColumn::FullName, "name")
      .column_as(BoardPostViewsColumn::CreatedAt, "viewed_at")
      .order_by(BoardPostViewsColumn::CreatedAt, Order::Desc);
    let items = pagination.paginate(items).into_model::<BoardPostViewerItem>().all(&txn).await?;

    txn.commit().await?;

    Ok(List::new(items, count))
  }

  /// Who may see the viewer list, per the board's `viewer_visibility`.
  async fn check_viewer_visibility<C: ConnectionTrait>(
    &self,
    post: &BoardPostsModel,
    visibility: &entity::bps::boards::BoardPostRecordVisibility,
    db: &C,
  ) -> Result<(), SumidaError> {
    use entity::bps::boards::BoardPostRecordVisibility::*;

    if self.is_superuser(db).await? {
      return Ok(());
    }
    let ok = match visibility {
      Public => true,
      MembersOnly => self.session.profile.is_authorized,
      AuthorOnly => self.session.profile.is_authorized && post.user_id == Some(self.session.profile.id),
      Private => false,
    };
    if ok { Ok(()) } else { Err(SumidaError::NoAccessPermission) }
  }

  pub async fn create(
    &self,
    data: CreateBoardPost,
  ) -> Result<InsertResult<BoardPostsActiveModel>, SumidaError> {
    let txn = self.state.db().begin().await?;

    let Some(board) = Boards::find_by_id(data.board_id).one(&txn).await? else {
      return Err(SumidaError::NoData("Board".into(), data.board_id.to_string()));
    };

    // `board#create = edit`, and `board#edit` already holds the intersection with the group,
    // `group->edit & editor_or_own_here`. On a board without a group (`boards.group_id IS NULL`) that
    // branch dies and only the board's own permission remains.
    Authz::try_check("board", board.id, "create", &self.subject(), &txn).await?;

    // A reply or a comment hangs under a post of the board the caller was just allowed to write in.
    let parent_id: Option<i32> = data.parent_id.clone().into();
    if let Some(parent_id) = parent_id {
      self.guard_parent(parent_id, board.id, &txn).await?;
    }

    // Store attached file IDs for later processing
    let attached_file_uuids = data.attached_file_uuids.clone();
    let content_type = data.content_type.clone();
    let content_for_files: Option<String> = data.content.clone().into();
    util::validate_lengths(Some(&data.title), content_for_files.as_deref())?;
    let plain_text = data.parse_plain_text()?;
    let password = data.password.clone();

    let mut am = data.into_active_model();
    am.user_id = Set(Some(self.session.profile.id));
    am.password = if let Nullable::Value(password) = password {
      Set(Some(hash_password(password).map_err(|err| SumidaError::Unknown(500, err.to_string()))?))
    } else {
      NotSet
    };

    let result = BoardPosts::insert(am).exec(&txn).await?;
    let post_id = result.last_insert_id;

    // Update `text_tsv`(tsvector) column
    BoardPosts::update_text(post_id, plain_text, &txn).await?;

    // Associate attached files (explicit + inline references in the body) with the created post.
    util::claim_post_files(
      board.id,
      post_id,
      self.session.profile.id,
      attached_file_uuids.unwrap_or_default(),
      content_for_files.as_deref(),
      &content_type,
      &txn,
    )
    .await?;

    // The author's ownership is not planted as a separate policy row. `board_post#author` derives from
    // the `board_posts.user_id` `Set` just above, so no second copy exists to drift from the stored row.
    txn.commit().await?;

    Ok(result)
  }

  /// The parent a new post names: a live post in the same board, which this caller can see. Without
  /// this, a comment written where the caller may write would show under a post of a board they may
  /// only read, or under a post they cannot read at all.
  async fn guard_parent<C: ConnectionTrait>(
    &self,
    parent_id: i32,
    board_id: i32,
    txn: &C,
  ) -> Result<(), SumidaError> {
    let parent = BoardPosts::find_by_id(parent_id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("BoardPost".to_string(), parent_id.to_string()))?;
    if parent.board_id != board_id {
      return Err(SumidaError::BadRequest("a post's parent must be in the same board".into()));
    }
    self.guard_visible(&parent, txn).await
  }

  /// The post is one this caller's `board_post#view` scope reaches, and its content visibility lets
  /// them see it.
  async fn guard_visible<C: ConnectionTrait>(
    &self,
    post: &BoardPostsModel,
    txn: &C,
  ) -> Result<(), SumidaError> {
    if self.select(BoardPosts::find_by_id(post.id))?.count(txn).await? == 0 {
      return Err(SumidaError::NoAccessPermission);
    }
    let board = Boards::find_by_id(post.board_id)
      .one(txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Board".to_string(), post.board_id.to_string()))?;
    let user_id = if self.session.profile.is_authorized { Some(self.session.profile.id) } else { None };
    if !util::check_post_visible(
      user_id,
      post.user_id,
      self.is_superuser(txn).await?,
      board.content_visibility,
      post.content_visibility.clone(),
    )? {
      return Err(SumidaError::NoAccessPermission);
    }
    Ok(())
  }

  /// The gate a post's attached files are read through: the post must be one `get` would answer this
  /// caller — the `board_post#view` row scope, the post password (which a file URL never carries, so
  /// a protected post's files reach its author and administrators only) and the content visibility.
  pub(crate) async fn guard_attachment_read<C: ConnectionTrait>(
    &self,
    post_id: i32,
    txn: &C,
  ) -> Result<(), SumidaError> {
    let post = BoardPosts::find_by_id(post_id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("BoardPost".to_string(), post_id.to_string()))?;
    if self.select(BoardPosts::find_by_id(post_id))?.count(txn).await? == 0 {
      return Err(SumidaError::NoAccessPermission);
    }
    self.guard_post_read(&post, None, txn).await
  }

  /// Permission check for editing/deleting a post.
  ///
  /// The whole decision lies inside the one `board_post#edit` predicate:
  ///
  /// ```text
  /// allowed = (group_allow && board_allow) || author
  /// denied  = group_deny  || board_deny    || post_deny
  /// result  = allowed && !denied
  /// ```
  ///
  /// `board->edit` already holds the intersection with the group, and blocks are subtracted
  /// **outside** the union, so the author's ownership cannot get around them. Assembling this
  /// arithmetic on the caller's side would let the next caller leave a term out.
  async fn authorize_post_mutation<C: sea_orm::ConnectionTrait>(
    &self,
    action: &str,
    post_id: i32,
    txn: &C,
  ) -> Result<(), SumidaError> {
    let permission = if action == "delete" { "remove" } else { "edit" };
    Authz::try_check(RESOURCE, post_id, permission, &self.subject(), txn).await
  }

  pub async fn update(&self, id: i32, data: UpdateBoardPost) -> Result<BoardPostsModel, SumidaError> {
    let txn = self.state.db().begin().await?;

    let post = BoardPosts::find_by_id(id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Post".to_string(), id.to_string()))?;
    let board = Boards::find_by_id(post.board_id)
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Board".to_string(), post.board_id.to_string()))?;

    // Operator permission (board_group AND board) OR author ownership (board_post)
    self.authorize_post_mutation("update", id, &txn).await?;

    if board.is_versioned {
      let mut am = post.clone().into_active_model();
      am.id = NotSet;
      am.parent_id = Set(Some(id));
      am.created_at = NotSet;
      am.updated_at = NotSet;
      am.scheduled_at = NotSet;
      am.deleted_at = NotSet;
      am.status = Set(BoardPostStatus::Archived);
      BoardPosts::insert(am).exec(&txn).await?;
    }

    let content_type = post.content_type.clone();
    // Only reconcile inline references when content is actually present in this PATCH:
    // a value (or explicit null = cleared) is parsed; an undefined field leaves attachments alone.
    let parse_content: Option<String> = if data.content.has_value() {
      data.content.clone().into()
    } else if data.content.is_null() {
      Some(String::new())
    } else {
      None
    };
    let attached_file_uuids = data.attached_file_uuids.clone();
    let detached_file_uuids = data.detached_file_uuids.clone();
    util::validate_lengths(data.title.0.as_deref(), parse_content.as_deref())?;
    let plain_text = data.parse_plain_text(content_type.clone())?;
    let password = data.password.clone();

    let mut am = data.into_active_model();
    am.id = Set(id);
    am.password = if let Nullable::Value(password) = password {
      Set(Some(hash_password(password).map_err(|err| SumidaError::Unknown(500, err.to_string()))?))
    } else {
      NotSet
    };

    let item = BoardPosts::update(am).exec(&txn).await?;
    BoardPosts::update_text(id, plain_text, &txn).await?;

    util::claim_post_files(
      board.id,
      id,
      self.session.profile.id,
      attached_file_uuids.unwrap_or_default(),
      parse_content.as_deref(),
      &content_type,
      &txn,
    )
    .await?;

    if let Some(file_uuids) = detached_file_uuids {
      util::unclaim_post_files(id, file_uuids, &txn).await?;
    }

    txn.commit().await?;

    Ok(item)
  }

  pub async fn delete(&self, id: i32) -> Result<(), SumidaError> {
    let txn = self.state.db().begin().await?;

    // The existence check stays; the board row is no longer read. The rules follow the group and board
    // branches themselves inside `board_post#remove`.
    BoardPosts::find_by_id(id)
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .one(&txn)
      .await?
      .ok_or_else(|| SumidaError::NoData("Post".to_string(), id.to_string()))?;

    // Operator permission (board_group AND board) OR author ownership (board_post)
    self.authorize_post_mutation("delete", id, &txn).await?;

    // Soft delete cascades to the comment/reply subtree (an FK cascade does not fire on a soft delete).
    let ids = util::collect_descendant_post_ids(id, &txn).await?;

    // Free each post's attached files, then mark the whole subtree deleted.
    for post_id in &ids {
      util::release_all_post_files(*post_id, &txn).await?;
    }

    BoardPosts::update_many()
      .set(BoardPostsActiveModel {
        status: Set(BoardPostStatus::Deleted),
        deleted_at: Set(Some(chrono::Utc::now())),
        ..Default::default()
      })
      .filter(BoardPostsColumn::Id.is_in(ids.clone()))
      .filter(BoardPostsColumn::DeletedAt.is_null())
      .exec(&txn)
      .await?;

    txn.commit().await?;

    Ok(())
  }

  async fn load_replies_tree<T: Reply + FromQueryResult, C: ConnectionTrait>(
    &self,
    query: Select<BoardPosts>,
    parent_ids: &[i32],
    reply_kind: BoardPostKind,
    db: &C,
  ) -> Result<HashMap<i32, Vec<T>>, SumidaError> {
    let mut replies_by_parent: HashMap<i32, Vec<T>> = HashMap::new();
    let mut current_parent_ids = parent_ids.to_vec();
    let superuser = self.is_superuser(db).await?;

    while !current_parent_ids.is_empty() {
      let replies = util::with_conditional_post_columns(
        self.session.profile.get_id(),
        superuser,
        query
          .clone()
          .filter(BoardPostsColumn::Kind.eq(reply_kind.clone()))
          .filter(BoardPostsColumn::ParentId.is_in(current_parent_ids.clone()))
          .order_by(BoardPostsColumn::CreatedAt, Order::Asc)
          .column_as(Expr::cust("NULL::tsvector"), "snippet"),
      )
      .into_model::<T>()
      .all(db)
      .await?;

      if replies.is_empty() {
        break;
      }

      current_parent_ids.clear();

      for reply in replies {
        if let Some(parent_id) = reply.get_parent_id() {
          current_parent_ids.push(reply.get_id());
          replies_by_parent.entry(parent_id).or_default().push(reply);
        }
      }
    }

    Ok(replies_by_parent)
  }

  fn attach_list_item_replies(
    &self,
    items: &mut [BoardPostListItem],
    replies_by_parent: &mut HashMap<i32, Vec<BoardPostListItem>>,
  ) {
    for item in items {
      if let Some(mut replies) = replies_by_parent.remove(&item.common.id) {
        self.attach_list_item_replies(&mut replies, replies_by_parent);
        item.replies = Some(replies);
      }
    }
  }

  fn attach_view_children(
    &self,
    views: &mut [GetBoardPost],
    comments_by_parent: &mut HashMap<i32, Vec<GetBoardPost>>,
    replies_by_parent: &mut HashMap<i32, Vec<GetBoardPost>>,
  ) {
    for view in views {
      if let Some(mut comments) = comments_by_parent.remove(&view.common.id) {
        self.attach_view_children(&mut comments, comments_by_parent, replies_by_parent);
        view.comments = Some(comments);
      }

      if let Some(mut replies) = replies_by_parent.remove(&view.common.id) {
        self.attach_view_children(&mut replies, comments_by_parent, replies_by_parent);
        view.replies = Some(replies);
      }
    }
  }
}
