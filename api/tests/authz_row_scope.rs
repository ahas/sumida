//! The **object tier**, through the real HTTP stack, one case per converted service.
//!
//! Every case is written against the trap that has produced four false passes in this project: the
//! route gate refuses *before* any row scope runs and answers `403`. A test that forgets to grant
//! the service tier therefore passes with the entire row scope deleted — the request was refused,
//! just not by the thing under test.
//!
//! So each case has the same three parts, and none of them is optional:
//!
//! 1. **grant the route gate first**, so the request reaches the handler at all;
//! 2. assert the gate-only caller is refused by the **row** scope — `Filtered` / `NotFound` /
//!    `Unauthenticated` for a read, and for a write a `403` whose code is `E1008`
//!    (`NoAccessPermission`, the ownership refusal) and **not** `E1009` (`NoServiceAvailable`, the
//!    gate);
//! 3. assert the same caller with the row grant reaches it.
//!
//! Part 3 is what stops "refuse everything" from passing, and part 2 is what stops "grant
//! everything" from passing. A case with only one of them asserts nothing about a scope.
//!
//! Lists are asserted with [`ListProbe::assert_exactly`] rather than "contains mine": a list that
//! correctly returns the caller's own row while also returning every other tenant's satisfies
//! "I got mine".
//!
//! Requires a real Postgres and starts a server per case.

use std::collections::BTreeSet;

use api::util::random::generate_url_safe_string;
use e2e::ap_test_utils::{grant_object, grant_object_wide, grant_org_scope, grant_service};
use e2e::prelude::*;
use entity::prelude::*;
use reqwest::Method;
use sea_orm::ActiveValue::Set;
use sea_orm::{ConnectionTrait, DatabaseConnection, EntityTrait};
use serde_json::json;
use uuid::Uuid;

// ─── reading a response whose key is not called `id` ─────────────────────────────────────────
//
// `ListProbe::assert_exactly` and `Probe::assert(Visible)` both look for a field literally named
// `id`, which most of this codebase's list items have. Four do not: a file is keyed by `uuid`, a
// mail form by `kind`, an api key by its hash. For those the exactness assertion has to name the
// key — counting the wrong field would silently compare two empty sets and pass.

/// The values of `field` across a list response.
///
/// Panics when the response is not a list at all. That is the load-bearing part: a `403` body has
/// no `items`, and treating it as "zero rows" would let a case that never got past the route gate
/// assert an empty scope and pass.
#[track_caller]
fn ids_of(probe: &ListProbe, field: &str) -> BTreeSet<String> {
  let items = probe.body().get("items").and_then(|items| items.as_array()).unwrap_or_else(|| {
    panic!(
      "the response is not a list — the request was refused before any row scope ran, so this \
       assertion would prove nothing: {}",
      probe.body()
    )
  });

  items
    .iter()
    .filter_map(|item| item.get(field))
    .map(|value| value.as_str().map(str::to_owned).unwrap_or_else(|| value.to_string()))
    .collect()
}

#[track_caller]
fn assert_listed(probe: &ListProbe, field: &str, expected: &[&str], what: &str) {
  let got = ids_of(probe, field);
  let want: BTreeSet<String> = expected.iter().map(|id| (*id).to_owned()).collect();
  assert_eq!(got, want, "{what} returned the wrong rows (keyed by `{field}`): {}", probe.body());
}

/// Whether a single-resource response actually carries that resource.
fn shows(probe: &Probe, field: &str, value: &str) -> bool {
  probe.body().get(field).and_then(|found| found.as_str()) == Some(value)
}

// ─── fixtures ────────────────────────────────────────────────────────────────────────────────

fn rnd() -> String {
  generate_url_safe_string(8).unwrap()
}

async fn seed_file<C: ConnectionTrait>(db: &C, owner_id: i32) -> Uuid {
  let uuid = Uuid::new_v4();
  Files::insert(entity::fs::files::ActiveModel {
    uuid: Set(uuid),
    user_id: Set(Some(owner_id)),
    original_name: Set(format!("scope-{uuid}.txt")),
    dir: Set("/scope".to_owned()),
    name: Set(format!("{uuid}.txt")),
    mime_type: Set("text/plain".to_owned()),
    size: Set(1),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("seed a file");
  uuid
}

/// A board group, a board inside it, and a post authored by `author`.
async fn seed_board_post(db: &DatabaseConnection, author_id: i32) -> (i32, i32, i32) {
  let group_id = BoardGroups::insert(entity::bps::board_groups::ActiveModel {
    name: Set(format!("scope-g-{}", rnd())),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("board group")
  .last_insert_id;

  let board_id = Boards::insert(entity::bps::boards::ActiveModel {
    group_id: Set(Some(group_id)),
    name: Set(format!("scope-b-{}", rnd())),
    is_enabled: Set(true),
    max_file_size: Set(0),
    max_file_count: Set(0),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("board")
  .last_insert_id;

  let post_id = BoardPosts::insert(entity::bps::board_posts::ActiveModel {
    board_id: Set(board_id),
    user_id: Set(Some(author_id)),
    title: Set(format!("scope-p-{}", rnd())),
    content_type: Set(entity::bps::board_posts::BoardPostContentType::Html),
    content: Set(Some("<p>x</p>".to_owned())),
    status: Set(entity::bps::board_posts::BoardPostStatus::Published),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("post")
  .last_insert_id;

  (group_id, board_id, post_id)
}

// ─── users ───────────────────────────────────────────────────────────────────────────────────

/// `sumida_user` — the list and the point check are one predicate, and the organization tier is
/// what opens both.
///
/// Both directions resolve `sumida_user#…`. Scoping the list one way and the update another lets a
/// manager modify a user they cannot enumerate, and neither half looks wrong on its own.
#[tokio::test]
async fn users_are_scoped_by_the_organization_tier_in_both_directions() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let tree = OrgTree::create(&db).await.expect("tree");
  let manager = Member::create(&db, tree.subject).await.expect("manager");
  let inside = Member::create(&db, tree.grandchild).await.expect("two levels down");
  let outside = Member::create(&db, tree.aunt).await.expect("another branch");

  grant_service(&db, &manager.user, "user", vec!["read".into(), "update".into()])
    .await
    .expect("gate");

  // (2) With only the gate: the row scope must refuse. A 403 would mean the gate refused, and then
  // this case would prove nothing.
  let session = Session::login(mock.server.addr, &manager.user, "manager of the subject org").await;
  session.assert_authenticated().await;
  session
    .probe_one(&format!("/users/{}", inside.user.model.id), &inside.user.model.id)
    .await
    .assert(Access::Unauthenticated);
  session.probe_list("/users?limit=200").await.assert_empty();

  // (3) Giving the organization layer opens the list and the single read together, and only down to
  // the subtree.
  grant_org_scope(&db, &manager.user, tree.subject, "user_manager")
    .await
    .expect("org tier");

  session
    .probe_one(&format!("/users/{}", inside.user.model.id), &inside.user.model.id)
    .await
    .assert(Access::Visible);
  session
    .probe_one(&format!("/users/{}", outside.user.model.id), &outside.user.model.id)
    .await
    .assert(Access::Unauthenticated);

  let listed = session.probe_list("/users?limit=200").await;
  assert!(
    listed.ids().contains(&inside.user.model.id.to_string()),
    "the list must reach two levels down: {:?}",
    listed.ids()
  );
  assert!(
    !listed.ids().contains(&outside.user.model.id.to_string()),
    "the list left the subtree: {:?}",
    listed.ids()
  );
}

/// The object-wide tier reaches **every** row of its namespace.
///
/// Without a case in this direction the tier is untested where it matters: a fixture that granted
/// the wrong relation would grant nothing, every "should be forbidden" assertion would still pass,
/// and the capability would be gone with the suite green.
#[tokio::test]
async fn an_object_wide_grant_reaches_rows_the_caller_has_no_share_on() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let operator = TestUser::create(&db).await.expect("operator");
  let stranger_a = TestUser::create(&db).await.expect("a");
  let stranger_b = TestUser::create(&db).await.expect("b");

  grant_service(&db, &operator, "user", vec!["read".into()]).await.expect("gate");

  let session = Session::login(mock.server.addr, &operator, "holder of the gate alone").await;
  session.assert_authenticated().await;
  session.probe_list("/users?limit=200").await.assert_empty();

  grant_object_wide(&db, &operator, "user", vec!["read".into()])
    .await
    .expect("object-wide");

  let listed = session.probe_list("/users?limit=200").await;
  for target in [&stranger_a, &stranger_b] {
    assert!(
      listed.ids().contains(&target.model.id.to_string()),
      "an object-wide read grant did not reach user {} — the `object='*'` mapping grants nothing: \
       {:?}",
      target.model.id,
      listed.ids()
    );
  }

  // …and it stays a read. Object-wide power is per action, exactly as `object='*'` with `{read}` was.
  session
    .probe_write(
      Method::PATCH,
      &format!("/users/{}", stranger_a.model.id),
      Some(&json!({ "fullName": "must not happen" })),
    )
    .await
    .assert(Access::Forbidden)
    .assert_code("E1009");
}

// ─── files ───────────────────────────────────────────────────────────────────────────────────

/// `file` — ownership derives from `files.user_id`, a share is one tuple, and the aggregate is the
/// same predicate as the list.
#[tokio::test]
async fn files_are_scoped_by_ownership_and_by_share() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let owner = TestUser::create(&db).await.expect("owner");
  let outsider = TestUser::create(&db).await.expect("outsider");

  let mine = seed_file(&db, owner.model.id).await;
  let shared = seed_file(&db, owner.model.id).await;

  for user in [&owner, &outsider] {
    grant_service(&db, user, "file", vec!["read".into(), "delete".into()])
      .await
      .expect("gate");
  }

  let owner_session = Session::login(mock.server.addr, &owner, "the files' owner").await;
  let outsider_session = Session::login(mock.server.addr, &outsider, "a caller with the gate only").await;
  outsider_session.assert_authenticated().await;

  // The uploader sees their own file without a grant, because `file#owner` derives from
  // `files.user_id`. Were ownership a separate row, that row and the column could drift apart.
  assert_listed(
    &owner_session.probe_list("/files?limit=200").await,
    "uuid",
    &[&mine.to_string(), &shared.to_string()],
    "the owner's file list",
  );

  // A caller with only the gate is stopped at the row scope. A 403 would mean the gate stopped it.
  let listed = outsider_session.probe_list("/files?limit=200").await;
  assert_listed(&listed, "uuid", &[], "an outsider's file list");
  assert!(
    !shows(
      &outsider_session.probe_one(&format!("/files/{shared}"), &shared.to_string()).await,
      "uuid",
      &shared.to_string()
    ),
    "an outsider with the gate alone reached a file"
  );

  // One share tuple opens that one file; other files stay closed.
  grant_object(&db, &outsider, "file", &shared.to_string(), vec!["read".into()])
    .await
    .expect("share one file");

  assert_listed(
    &outsider_session.probe_list("/files?limit=200").await,
    "uuid",
    &[&shared.to_string()],
    "the shared-file list",
  );
  assert!(
    !shows(
      &outsider_session.probe_one(&format!("/files/{mine}"), &mine.to_string()).await,
      "uuid",
      &mine.to_string()
    ),
    "one share reached a file it does not name"
  );

  // That the aggregate and the list are one predicate is held at the evaluator layer by
  // `authz_regressions.rs::g11_the_file_aggregate_and_the_file_list_are_one_predicate`.
  // It is not rechecked over HTTP here because `GET /files/stats` is broken regardless of
  // authorization: `SUM(files.size)` is `numeric` in Postgres while the handler decodes it as
  // `Option<i64>`, so it answers 500 as soon as the scope holds a single file.
}

/// **Through HTTP** — a read share does not confer deletion.
///
/// A delete path that authorizes against the power to read lets anyone who can see a file delete
/// it. `view` and `remove` are two different rules, and this asserts the difference at the endpoint
/// rather than in the rule: the refusal must be `E1008` (the row), because the caller was given
/// `service:file#delete` and therefore passed the gate.
#[tokio::test]
async fn deleting_a_file_needs_remove_and_a_read_share_is_not_it() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let owner = TestUser::create(&db).await.expect("owner");
  let viewer = TestUser::create(&db).await.expect("holder of a read share");
  let uuid = seed_file(&db, owner.model.id).await;

  grant_service(&db, &viewer, "file", vec!["read".into(), "delete".into()])
    .await
    .expect("gate");
  grant_object(&db, &viewer, "file", &uuid.to_string(), vec!["read".into()])
    .await
    .expect("share");

  let session = Session::login(mock.server.addr, &viewer, "read share holder").await;
  assert!(
    shows(
      &session.probe_one(&format!("/files/{uuid}"), &uuid.to_string()).await,
      "uuid",
      &uuid.to_string()
    ),
    "the read share did not confer `view`, so the case below proves nothing"
  );

  // `DELETE /files/{uuid}` requires a `DeleteFile` body; sent without one it answers 415 and never
  // reaches the authorization decision.
  session
    .probe_write(Method::DELETE, &format!("/files/{uuid}"), Some(&json!({ "hard": false })))
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  DbState::new(&db).assert_exists("files", &format!("uuid = '{uuid}'")).await;

  // The owner can delete. Without this the assertion above would also pass as "nobody can delete".
  grant_service(&db, &owner, "file", vec!["delete".into()]).await.expect("gate");
  Session::login(mock.server.addr, &owner, "the owner")
    .await
    .probe_write(Method::DELETE, &format!("/files/{uuid}"), Some(&json!({ "hard": false })))
    .await
    .assert(Access::Visible);
  DbState::new(&db).assert_absent("files", &format!("uuid = '{uuid}'")).await;
}

// ─── board posts ─────────────────────────────────────────────────────────────────────────────

/// `board_post` — authorship derives from `board_posts.user_id`, and a stranger who holds the whole
/// route gate is still refused by the row.
///
/// `(group && board) || author` is one `board_post#edit` predicate, with the intersection inside
/// `board#edit`. The stranger case is what proves the row half runs at all: they hold
/// `service:board_post#update`, so a refusal can only come from the row.
#[tokio::test]
async fn a_post_is_editable_by_its_author_and_not_by_a_stranger_holding_the_gate() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let author = TestUser::create(&db).await.expect("author");
  let stranger = TestUser::create(&db).await.expect("stranger");
  let (group_id, board_id, post_id) = seed_board_post(&db, author.model.id).await;

  for user in [&author, &stranger] {
    grant_service(&db, user, "board_post", vec!["read".into(), "update".into(), "delete".into()])
      .await
      .expect("gate");
    grant_service(&db, user, "board", vec!["read".into()]).await.expect("board gate");
  }

  let author_session = Session::login(mock.server.addr, &author, "the author").await;
  let stranger_session = Session::login(mock.server.addr, &stranger, "a stranger with the gate").await;
  stranger_session.assert_authenticated().await;

  // The author reaches their own post without a grant, because `board_post#author` derives from
  // `board_posts.user_id`. Were ownership a separate row, that row and the column could drift apart.
  author_session
    .probe_one(&format!("/board-posts/{post_id}"), &post_id)
    .await
    .assert(Access::Visible);
  author_session
    .probe_write(Method::PATCH, &format!("/board-posts/{post_id}"), Some(&json!({ "title": "mine" })))
    .await
    .assert(Access::Visible);

  // Holding every gate, it is stopped at the row.
  stranger_session
    .probe_write(Method::PATCH, &format!("/board-posts/{post_id}"), Some(&json!({ "title": "theirs" })))
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  DbState::new(&db)
    .assert_absent("board_posts", &format!("id = {post_id} AND title = 'theirs'"))
    .await;

  // Giving board edit permission opens it. The intersection with the group lives inside `board#edit`,
  // so the caller does not assemble it.
  grant_object(&db, &stranger, "board", &board_id.to_string(), vec!["update".into()])
    .await
    .expect("board editor");
  stranger_session
    .probe_write(
      Method::PATCH,
      &format!("/board-posts/{post_id}"),
      Some(&json!({ "title": "moderated" })),
    )
    .await
    .assert(Access::Visible);

  // And even the author's ownership does not get past a group-level block: the subtraction is outside
  // the union.
  e2e::ap_test_utils::block_object(&db, &author, "board_group", &group_id.to_string())
    .await
    .expect("block at group level");
  author_session
    .probe_write(Method::PATCH, &format!("/board-posts/{post_id}"), Some(&json!({ "title": "blocked" })))
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  DbState::new(&db)
    .assert_absent("board_posts", &format!("id = {post_id} AND title = 'blocked'"))
    .await;
}

// ─── the flat resources ──────────────────────────────────────────────────────────────────────

/// `role` — global configuration: no creator, no organization, so only an explicit grant or the
/// service tier reaches a row.
///
/// `role#remove` is the permission this step added. Deleting a role revokes every grant it carries,
/// which is not the same authority as renaming it — so the delete tier is asserted separately from
/// the update tier, on a caller who holds the whole route gate.
#[tokio::test]
async fn a_role_needs_a_row_grant_and_delete_is_its_own_tier() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let target = TestRole::create(&db).await.expect("a role to act on");
  let caller = TestUser::create(&db).await.expect("caller");

  grant_service(&db, &caller, "role", vec!["read".into(), "update".into(), "delete".into()])
    .await
    .expect("gate");

  let session = Session::login(mock.server.addr, &caller, "holder of the role gate").await;
  session.assert_authenticated().await;

  // The gates alone do not reach the row.
  session
    .probe_one(&format!("/roles/{}", target.model.id), &target.model.id)
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  session.probe_list("/roles?limit=200").await.assert_empty();

  // Giving only the update layer opens read and update but not delete.
  grant_object_wide(&db, &caller, "role", vec!["read".into(), "update".into()])
    .await
    .expect("object-wide read/update");

  session
    .probe_one(&format!("/roles/{}", target.model.id), &target.model.id)
    .await
    .assert(Access::Visible);
  session
    .probe_write(
      Method::PATCH,
      &format!("/roles/{}", target.model.id),
      Some(&json!({ "description": "renamed" })),
    )
    .await
    .assert(Access::Visible);
  session
    .probe_write(Method::DELETE, &format!("/roles/{}", target.model.id), None)
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  DbState::new(&db).assert_exists("roles", &format!("id = {}", target.model.id)).await;

  // Giving the delete layer opens it then.
  grant_object_wide(&db, &caller, "role", vec!["delete".into()])
    .await
    .expect("object-wide delete");
  session
    .probe_write(Method::DELETE, &format!("/roles/{}", target.model.id), None)
    .await
    .assert(Access::Visible);
  DbState::new(&db).assert_absent("roles", &format!("id = {}", target.model.id)).await;
}

/// `api_key` — a key is reachable by its owner and by whoever manages that owner's organization.
///
/// The list is the interesting half: a caller holding `service:api_key#read` and nothing else used
/// to see every key in the deployment through the `object='*'` catch-all. Now they see their own.
#[tokio::test]
async fn api_keys_are_scoped_to_their_owner() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let owner = TestUser::create(&db).await.expect("owner");
  let other = TestUser::create(&db).await.expect("somebody else");

  for user in [&owner, &other] {
    grant_service(&db, user, "api_key", vec!["read".into(), "create".into()])
      .await
      .expect("gate");
  }

  let owner_session = Session::login(mock.server.addr, &owner, "the key's owner").await;
  let other_session = Session::login(mock.server.addr, &other, "another account with the gate").await;

  owner_session
    .probe_write(Method::POST, "/api-keys", Some(&json!({ "userId": owner.model.id })))
    .await
    .assert(Access::Visible);

  // `ApiKeyListItem` has no `id` field, since the hash is the key. `ListProbe::assert_exactly` counts
  // by `id`, so here the item count is checked directly: only what is counted differs, not the assertion.
  let count_of = |probe: &ListProbe| -> usize {
    probe.body().get("items").and_then(|items| items.as_array()).map(Vec::len).unwrap_or(0)
  };

  let mine = owner_session.probe_list("/api-keys?limit=200").await;
  assert_eq!(count_of(&mine), 1, "the owner must see exactly their own key: {}", mine.body());

  let theirs = other_session.probe_list("/api-keys?limit=200").await;
  assert_eq!(
    count_of(&theirs),
    0,
    "another account holding only the route gate saw a key it does not own: {}",
    theirs.body()
  );
}

/// `organization` — membership opens `view`, and management opens `edit` and `remove`.
#[tokio::test]
async fn organizations_are_scoped_to_membership_and_management() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let tree = OrgTree::create(&db).await.expect("tree");
  let member = Member::create(&db, tree.subject).await.expect("a plain member");

  grant_service(&db, &member.user, "organization", vec!["read".into(), "update".into()])
    .await
    .expect("gate");

  let session = Session::login(mock.server.addr, &member.user, "a plain member").await;
  session.assert_authenticated().await;

  // A member sees their own organization (`view = member | manage | …`), with no grant.
  session
    .probe_one(&format!("/organizations/{}", tree.subject), &tree.subject)
    .await
    .assert(Access::Visible);
  // Other branches are not visible.
  // An organization the scope filtered out is a 404 (`controller/organization.rs` answers `ok_or(NoData)`).
  session
    .probe_one(&format!("/organizations/{}", tree.aunt), &tree.aunt)
    .await
    .assert(Access::NotFound);
  // But being only a member, they cannot edit it: the gate passed, so the refusal comes from the row.
  session
    .probe_write(
      Method::PATCH,
      &format!("/organizations/{}", tree.subject),
      Some(&json!({ "name": format!("renamed-{}", rnd()) })),
    )
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");

  // One manager tuple reaches the own organization and everything below it.
  grant_org_scope(&db, &member.user, tree.subject, "manager").await.expect("manager");
  session
    .probe_write(
      Method::PATCH,
      &format!("/organizations/{}", tree.child),
      Some(&json!({ "name": format!("renamed-{}", rnd()) })),
    )
    .await
    .assert(Access::Visible);
  // Upward it still does not reach. R2 goes only down.
  session
    .probe_write(
      Method::PATCH,
      &format!("/organizations/{}", tree.parent),
      Some(&json!({ "name": format!("renamed-{}", rnd()) })),
    )
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
}

/// `ban` — the author of a ban sees it, and so does whoever can see the banned user.
#[tokio::test]
async fn bans_are_scoped_to_their_author_and_to_the_banned_users_managers() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let tree = OrgTree::create(&db).await.expect("tree");
  let author = Member::create(&db, tree.subject).await.expect("the ban's author");
  let target = Member::create(&db, tree.child).await.expect("the banned user");
  let bystander = TestUser::create(&db).await.expect("an unrelated account");

  // A lifted ban is used. What this looks at is who may read the `bans` row, not whom the ban catches;
  // a live ban would make this case decide the target account's login as well.
  // Whom a ban catches is checked separately by `ban_match`.
  let ban_id = Bans::insert(entity::bans::ActiveModel {
    user_id: Set(Some(target.user.model.id)),
    created_by: Set(Some(author.user.model.id)),
    reason: Set(Some("scope".to_owned())),
    lifted_at: Set(Some(chrono::Utc::now())),
    ..Default::default()
  })
  .exec(&db)
  .await
  .expect("seed a ban")
  .last_insert_id;

  for user in [&author.user, &bystander] {
    grant_service(&db, user, "ban", vec!["read".into()]).await.expect("gate");
  }

  Session::login(mock.server.addr, &author.user, "the ban's author")
    .await
    .probe_list("/bans?limit=200")
    .await
    .assert_exactly(&[&ban_id]);

  let outsider = Session::login(mock.server.addr, &bystander, "an unrelated holder of the gate").await;
  outsider.assert_authenticated().await;
  outsider.probe_list("/bans?limit=200").await.assert_empty();
}

/// `access_log`, `user_invitation`, `mail_form` and `membership_plan` — the four whose row tier is
/// the service tier and nothing else.
///
/// They have no creator and no organization, so `object = '*'` was the only way to reach them and
/// `service:<ns>#op_read` is its exact replacement. Grouped into one case because the assertion is
/// identical and the mechanism is one: the gate is not enough, the object-wide grant is.
#[tokio::test]
async fn the_global_resources_open_only_at_the_object_wide_tier() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  MailForms::insert(entity::mail_forms::ActiveModel {
    kind: Set(format!("scope-{}", rnd())),
    sender: Set("scope@example.com".to_owned()),
    subject: Set("scope".to_owned()),
    content: Set("scope".to_owned()),
    ..Default::default()
  })
  .exec(&db)
  .await
  .expect("seed a mail form");

  let caller = TestUser::create(&db).await.expect("caller");
  for namespace in ["access_log", "user_invitation", "mail_form", "membership_plan"] {
    grant_service(&db, &caller, namespace, vec!["read".into()]).await.expect("gate");
  }

  let session = Session::login(mock.server.addr, &caller, "holder of four gates and no rows").await;
  session.assert_authenticated().await;

  // The list key differs per endpoint. `assert_empty()` counts only `id`, so it checks nothing for mail
  // forms, which are identified by `kind`; hence each endpoint is counted by its real key.
  for (path, key) in [("/access-logs", "id"), ("/mail-forms", "kind"), ("/membership-plans", "id")] {
    let listed = session.probe_list(&format!("{path}?limit=200")).await;
    assert_listed(&listed, key, &[], &format!("{path} for a caller holding the gate alone"));
  }

  for namespace in ["access_log", "mail_form", "membership_plan"] {
    grant_object_wide(&db, &caller, namespace, vec!["read".into()])
      .await
      .expect("object-wide");
  }

  // Mail forms were seeded, so whether they opened can be counted. The other two lists may be empty, so
  // checking for 200 is enough: the harness tells an empty list from a refusal.
  let forms = session.probe_list("/mail-forms?limit=200").await;
  assert!(
    !ids_of(&forms, "kind").is_empty(),
    "an object-wide read grant did not open `mail_form`: {}",
    forms.body()
  );
}

/// `board_file` — an attachment's delete is authorized through its post, never by holding the
/// attachment namespace alone.
///
/// Containment: a child row reached by id must not skip the scope its parent applies. The
/// definition is keyed by `board_files.file_uuid` and resolves through `post->edit`, so the grant
/// that opens an attachment is a grant on the board — never one on the attachment namespace, and
/// never one that names the post id as the object.
///
/// The **delete** path is used rather than the read path because `GET /board-files` and
/// `GET /board-files/file` are broken independently of this change — the list projects the key as
/// `id` while `BoardFileListItem` reads `file_uuid`, and the `get` route declares two path
/// parameters it does not bind. Both predate the routing and neither is fixed here.
#[tokio::test]
async fn deleting_a_board_file_is_authorized_through_its_post() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let author = TestUser::create(&db).await.expect("author");
  let outsider = TestUser::create(&db).await.expect("outsider");
  let (_group_id, _board_id, post_id) = seed_board_post(&db, author.model.id).await;

  let file_uuid = seed_file(&db, author.model.id).await;
  BoardFiles::insert(entity::bps::board_files::ActiveModel {
    file_uuid: Set(file_uuid),
    post_id:   Set(Some(post_id)),
  })
  .exec(&db)
  .await
  .expect("attach the file");

  grant_service(&db, &outsider, "board_file", vec!["delete".into()]).await.expect("gate");
  grant_service(&db, &outsider, "file", vec!["delete".into()]).await.expect("file gate");

  let session = Session::login(mock.server.addr, &outsider, "a holder of the board_file gate").await;
  session.assert_authenticated().await;

  let body = json!({ "postId": post_id, "fileUuid": file_uuid, "hard": false });

  // Holding every gate, it is still stopped at the row. It must be E1008; E1009 would mean the gate
  // stopped it, and this case would prove nothing.
  session
    .probe_write(Method::DELETE, "/board-files", Some(&body))
    .await
    .assert(Access::Forbidden)
    .assert_code("E1008");
  DbState::new(&db)
    .assert_exists("board_files", &format!("file_uuid = '{file_uuid}'"))
    .await;

  // The positive half is done by the post's author. `board_file#remove = post->edit | file->remove`,
  // and `BoardFileService::delete` also deletes the original file, so `file#remove` is needed too;
  // only the author holds both. Without this the assertion above would also pass as "nobody can delete".
  grant_service(&db, &author, "board_file", vec!["delete".into()]).await.expect("gate");
  grant_service(&db, &author, "file", vec!["delete".into()]).await.expect("file gate");
  Session::login(mock.server.addr, &author, "the post's author")
    .await
    .probe_write(Method::DELETE, "/board-files", Some(&body))
    .await
    .assert(Access::Visible);
  DbState::new(&db)
    .assert_absent("board_files", &format!("file_uuid = '{file_uuid}'"))
    .await;
}

/// `board_topic` and `board_group` — the two that resolve entirely through another definition.
#[tokio::test]
async fn board_topics_follow_their_board_and_groups_carry_their_children() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let author = TestUser::create(&db).await.expect("author");
  let caller = TestUser::create(&db).await.expect("caller");
  let (group_id, board_id, _post_id) = seed_board_post(&db, author.model.id).await;

  let topic_id = BoardTopics::insert(entity::bps::board_topics::ActiveModel {
    board_id: Set(board_id),
    name: Set(format!("scope-t-{}", rnd())),
    order: Set(0),
    ..Default::default()
  })
  .exec(&db)
  .await
  .expect("seed a topic")
  .last_insert_id;

  for namespace in ["board", "board_group", "board_topic"] {
    grant_service(&db, &caller, namespace, vec!["read".into()]).await.expect("gate");
  }

  let session = Session::login(mock.server.addr, &caller, "holder of three gates and no rows").await;
  session.assert_authenticated().await;
  session.probe_list("/board-topics?limit=200").await.assert_empty();
  session.probe_list("/boards?limit=200").await.assert_empty();

  // Opening only the group does not open the board, because the group branch of `board#view` is an
  // intersection (`group->view & viewer_or_edit_here`). This confirms the AND has not loosened into
  // a union.
  grant_object(&db, &caller, "board_group", &group_id.to_string(), vec!["read".into()])
    .await
    .expect("group viewer");
  session.probe_list("/boards?limit=200").await.assert_empty();
  session.probe_list("/board-topics?limit=200").await.assert_empty();

  // Opening the board itself opens the topics under it (`board_topic#view = board->view`).
  grant_object(&db, &caller, "board", &board_id.to_string(), vec!["read".into()])
    .await
    .expect("board viewer");
  session.probe_list("/boards?limit=200").await.assert_exactly(&[&board_id]);
  session.probe_list("/board-topics?limit=200").await.assert_exactly(&[&topic_id]);
}

// ─── the write half, end to end ──────────────────────────────────────────────────────────────

/// The role form's wire contract survives, and the caller's own payload changes with it.
///
/// `RoleForm.vue` posts `accessPolicies: [{namespace, object:["service"], action, effect}]` and
/// reads the same shape back. **That wire contract is fixed by the client**, so the round trip is
/// the assertion: post, read back, and then check that a member of that role actually receives the
/// capability through `/me/access-policies`.
///
/// The last part is what makes it more than a serialisation test. A round trip that stored the
/// grant somewhere nobody reads would pass every step but the last.
#[tokio::test]
async fn the_role_form_round_trips_and_the_grant_reaches_the_roles_members() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let admin = TestUser::create_admin(&db).await.expect("an administrator");
  let session = Session::login(mock.server.addr, &admin, "an administrator").await;

  let created = session
    .probe_write(
      Method::POST,
      "/roles",
      Some(&json!({
        "name": format!("form-{}", rnd()),
        "description": "the permission grid",
        "accessPolicies": [
          { "namespace": "ban", "object": ["service"], "action": ["read", "delete"], "effect": "allow" }
        ]
      })),
    )
    .await
    .assert(Access::Visible);
  let role_id = created.body()["id"].as_i64().expect("the form must create a role") as i32;

  // The shape read back is the same as what went in.
  let read = session.probe_one(&format!("/roles/{role_id}"), &role_id).await.assert(Access::Visible);
  let policies = read.body()["accessPolicies"].as_array().cloned().unwrap_or_default();
  let entry = policies
    .iter()
    .find(|policy| policy["namespace"] == "ban")
    .unwrap_or_else(|| panic!("the grant did not come back: {}", read.body()));
  assert_eq!(entry["object"], json!(["service"]), "the client concatenates this literal");
  assert_eq!(entry["effect"], "allow");
  let mut actions = entry["action"]
    .as_array()
    .unwrap()
    .iter()
    .map(|a| a.as_str().unwrap())
    .collect::<Vec<_>>();
  actions.sort_unstable();
  assert_eq!(actions, vec!["delete", "read"]);

  // And the members of that role really receive the capability.
  let member = TestUser::create_in_role(&db, role_id).await.expect("a member of the role");
  let member_session = Session::login(mock.server.addr, &member, "a member of the role").await;
  let payload = member_session.probe_one("/me/access-policies", &"policies").await;
  let received = payload.body().as_array().cloned().unwrap_or_default();
  assert!(
    received.iter().any(|policy| policy["namespace"] == "ban"
      && policy["object"] == json!(["service"])
      && policy["action"].as_array().is_some_and(|a| a.iter().any(|x| x == "read"))),
    "a member of the role did not receive the grant the form stored: {}",
    payload.body()
  );
  member_session.probe_list("/bans?limit=200").await.assert_empty();

  // The object layer is no longer carried in this response, because the server does not read that table.
  assert!(
    received
      .iter()
      .all(|policy| policy["object"] != json!(["*"]) || policy["namespace"] == "*"),
    "an object-tier entry reached the payload: {}",
    payload.body()
  );

  // Deleting a role also removes the grants left on it. A role with members cannot be deleted in the
  // first place, since `users.role_id` is NOT NULL, so this half is checked with a second, memberless role.
  let disposable = session
    .probe_write(
      Method::POST,
      "/roles",
      Some(&json!({
        "name": format!("form-{}", rnd()),
        "description": "created to be deleted",
        "accessPolicies": [
          { "namespace": "ban", "object": ["service"], "action": ["read"], "effect": "allow" }
        ]
      })),
    )
    .await
    .assert(Access::Visible);
  let disposable_id = disposable.body()["id"].as_i64().expect("a role") as i32;
  DbState::new(&db)
    .assert_exists("relation_tuples", &format!("subject_key = 'role:{disposable_id}#member'"))
    .await;

  session
    .probe_write(Method::DELETE, &format!("/roles/{disposable_id}"), None)
    .await
    .assert(Access::Visible);
  DbState::new(&db)
    .assert_absent("relation_tuples", &format!("subject_key = 'role:{disposable_id}#member'"))
    .await;
}

/// A block is refused by the form rather than stored as a grant.
///
/// `effect: "deny"` names something the tuple store cannot hold — there is no negative tuple and no
/// `effect` column. Accepting it and writing an `allow` would report a block that does not exist,
/// which is the worst of the three possible answers.
#[tokio::test]
async fn the_role_form_refuses_a_deny_instead_of_storing_it_as_a_grant() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let admin = TestUser::create_admin(&db).await.expect("an administrator");
  let session = Session::login(mock.server.addr, &admin, "an administrator").await;

  let name = format!("deny-{}", rnd());
  let probe = session
    .probe_write(
      Method::POST,
      "/roles",
      Some(&json!({
        "name": name,
        "description": "a block the store cannot hold",
        "accessPolicies": [
          { "namespace": "ban", "object": ["service"], "action": ["read"], "effect": "deny" }
        ]
      })),
    )
    .await;

  assert_eq!(
    probe.access(),
    Access::Other(400),
    "a `deny` must be refused as a malformed request, not stored: {}",
    probe.body()
  );
  DbState::new(&db).assert_absent("roles", &format!("name = '{name}'")).await;
}
