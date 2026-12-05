use api::service::prelude::*;
use api::util::pagination::List;
use e2e::ap_test_utils;
use e2e::prelude::*;
use entity::prelude::*;
use infra::session::{UserEnvironment, is_banned};
use sea_orm::{DatabaseConnection, EntityTrait, Set};

#[tokio::test]
async fn health_should_return_ok() {
  let Mock { ref client, .. } = Mock::new().await;

  let resp = client.get("/health").send().await.expect("Failed to fetch GET from /health");
  assert!(resp.status().is_success());

  let body = resp.text().await.expect("Failed to read text from response");
  assert_eq!(body, "ok");
}

// User Controller specific tests
#[tokio::test]
async fn test_user_read_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "username": format!("newuser-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "New User",
      "organizationId": target_user.model.organization_id,
      "roleId": target_user.model.role_id
    }),
    update_data: serde_json::json!({
      "fullName": "Updated Name"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "user",
    base_url:  "/users",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_read_permission(&mock, target_user.model.id).await;
}

#[tokio::test]
async fn test_user_create_permissions_comprehensive() {
  // Written out rather than through `PermissionTestSuite::test_create_permission`: an account is
  // opened in a role, and a role is global — its grants reach everyone in it — so a creator who is
  // not a platform administrator may name only a role it may grant. The creator here is made that
  // role's admin; the suite's own creator is made inside the suite and could not be.
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let role = TestRole::create(&db).await.expect("Failed to create the role");

  let body = || {
    serde_json::json!({
      "username": format!("newuser-{}@example.com", api::util::random::generate_url_safe_string(8).unwrap()),
      "password": "password123",
      "fullName": "New User",
      "organizationId": 0,
      "roleId": role.model.id,
    })
  };

  let creator = TestUser::create(&db).await.expect("Failed to create test user");
  ap_test_utils::grant_service(&db, &creator, "user", vec!["create".to_string()])
    .await
    .expect("Failed to grant create permission");
  ap_test_utils::tuple(
    &db,
    "role",
    &role.model.id.to_string(),
    "admin",
    api::authz::write::SubjectKey::user(creator.model.id),
  )
  .await
  .expect("Failed to make the creator the role's admin");

  creator.login(&mock.client).await;
  let resp = mock
    .client
    .post("/users")
    .json(&body())
    .send()
    .await
    .expect("Failed to send POST request");
  assert_eq!(resp.status(), reqwest::StatusCode::CREATED, "Should be able to create with permission");

  let mock2 = Mock::new().await;
  let outsider = TestUser::create(&db).await.expect("Failed to create test user");
  outsider.login(&mock2.client).await;
  let resp = mock2
    .client
    .post("/users")
    .json(&body())
    .send()
    .await
    .expect("Failed to send POST request");
  assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN, "Should be forbidden without permission");
}

#[tokio::test]
async fn test_user_update_permissions_comprehensive() {
  // User update authorization differs from other resources: a non-admin operator may only
  // update users in their own organization (or descendant orgs) and must hold an `org:user`
  // update policy (see UserService::update). So we put the operator and target in the SAME
  // organization and grant the `org:user` policy, rather than using the generic `user` suite.
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let operator = TestUser::create(&db).await.expect("Failed to create operator");
  // Target user in the same organization as the operator.
  let target_user = TestUser::create_in_org(&db, operator.model.organization_id)
    .await
    .expect("Failed to create target user");

  // update has a two-stage gate:
  //   (1) the `service_ap!("user", update)` route layer → `service:user#update`
  //   (2) the row guard → `sumida_user:<id>#edit`, which the caller reaches through
  //       `org->manage_user` — one tuple on the organization covers it and every descendant.
  ap_test_utils::grant_service(&db, &operator, "user", vec!["update".to_string()])
    .await
    .expect("Failed to grant user service permission");
  ap_test_utils::grant_org_scope(&db, &operator, operator.model.organization_id, "user_manager")
    .await
    .expect("Failed to grant the organization's user-manager tier");

  operator.login(&mock.client).await;
  let resp = mock
    .client
    .patch(&format!("/users/{}", target_user.model.id))
    .json(&serde_json::json!({ "fullName": "Updated Name" }))
    .send()
    .await
    .expect("Failed to send PATCH request");
  assert_eq!(
    resp.status(),
    reqwest::StatusCode::OK,
    "Should be able to update with org:user permission"
  );

  // Without permission: a fresh operator with no policy is forbidden.
  let mock2 = Mock::new().await;
  let no_perm = TestUser::create(&db).await.expect("Failed to create user");
  no_perm.login(&mock2.client).await;
  let resp = mock2
    .client
    .patch(&format!("/users/{}", target_user.model.id))
    .json(&serde_json::json!({ "fullName": "Updated Name" }))
    .send()
    .await
    .expect("Failed to send PATCH request");
  assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN, "Should be forbidden without permission");
}

#[tokio::test]
async fn test_user_delete_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "username": format!("newuser-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "New User",
      "organizationId": target_user.model.organization_id,
      "roleId": target_user.model.role_id
    }),
    update_data: serde_json::json!({
      "fullName": "Updated Name"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "user",
    base_url:  "/users",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_delete_permission(&mock, target_user.model.id).await;
}

/// Removing an account leaves its sign-in rows behind, naming no account.
///
/// The log's `user_id` is nullable and its key answers a delete with `SET NULL`, so the operation
/// record outlives the account; reading the whole row back is what proves the kept row decodes.
#[tokio::test]
async fn deleting_an_account_keeps_its_access_logs() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let admin = TestUser::create_admin(&db).await.expect("Failed to create admin");
  let target = TestUser::create(&db).await.expect("Failed to create target user");
  let log_id = seed_access_log(&db, target.model.id).await;

  admin.login(&mock.client).await;
  let resp = mock
    .client
    .delete(&format!("/users/{}", target.model.id))
    .send()
    .await
    .expect("Failed to send DELETE request");
  assert_eq!(
    resp.status(),
    reqwest::StatusCode::OK,
    "Deleting an account that has signed in should succeed"
  );

  assert!(
    Users::find_by_id(target.model.id)
      .one(&db)
      .await
      .expect("Failed to read users")
      .is_none(),
    "The account should be gone"
  );
  let kept = AccessLogs::find_by_id(log_id)
    .one(&db)
    .await
    .expect("Failed to read access logs")
    .expect("The account's sign-in row should outlive the account");
  assert_eq!(kept.user_id, None, "the kept row names no account");
}

/// Removing the account that issued a ban leaves that ban in force.
///
/// `bans.created_by` records who acted, not who the ban applies to, so the row survives with its
/// issuer column emptied rather than being removed along the issuer — the ban names its own account,
/// and a disposition still holds whatever becomes of the person who wrote it down.
#[tokio::test]
async fn removing_the_issuing_admin_leaves_the_ban_in_force() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let issuer = TestUser::create_admin(&db).await.expect("Failed to create the issuing admin");
  let operator = TestUser::create_admin(&db).await.expect("Failed to create the removing admin");
  let target = TestUser::create(&db).await.expect("Failed to create target user");
  let ban_id = seed_ban(&db, target.model.id, issuer.model.id).await;

  operator.login(&mock.client).await;
  let resp = mock
    .client
    .delete(&format!("/users/{}", issuer.model.id))
    .send()
    .await
    .expect("Failed to send DELETE request");
  assert_eq!(
    resp.status(),
    reqwest::StatusCode::OK,
    "Removing an admin that had issued a ban should succeed"
  );

  let ban = Bans::find_by_id(ban_id).one(&db).await.expect("Failed to read the ban");
  assert!(ban.is_some(), "The ban should still be recorded after its issuer was removed");
  assert!(
    ban.unwrap().created_by.is_none(),
    "The issuer column is emptied rather than the row removed"
  );
  assert!(
    is_banned(Some(target.model.id), &arriving_from("127.0.0.1"), &db)
      .await
      .expect("Failed to ask whether the ban holds"),
    "The account the ban names is still shut out"
  );
}

#[tokio::test]
async fn test_user_list_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "username": format!("newuser-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "New User",
      "organizationId": target_user.model.organization_id,
      "roleId": target_user.model.role_id
    }),
    update_data: serde_json::json!({
      "fullName": "Updated Name"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "user",
    base_url:  "/users",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_list_permission(&mock).await;
}

// The definitions covered here have no per-object block. Blocking is a property of the rules, and the
// `blocked` relation expressing it is declared only by the three board definitions
// (`board_group`/`board`/`board_post`). A block test on a definition that cannot block would only pretend.
// Block precedence itself is held by `api/tests/board.rs::test_board_block_precedence_comprehensive`.

#[tokio::test]
async fn test_user_admin_bypass_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  // Create test data
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "username": format!("newuser-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "New User",
      "organizationId": target_user.model.organization_id,
      "roleId": target_user.model.role_id
    }),
    update_data: serde_json::json!({
      "fullName": "Updated Name"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "user",
    base_url:  "/users",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);

  // Test admin bypass functionality in isolation
  test_suite.test_admin_bypass(&mock, target_user.model.id).await;
}

#[tokio::test]
async fn test_user_create_permission_debug() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");

  // Grant create permission. `sumida_user` has no `create` permission: before creation there is no
  // row to decide on, so the route gate is the only layer.
  ap_test_utils::grant_service(&db, &user, "user", vec!["create".to_string()])
    .await
    .expect("Failed to grant create permission");

  let create_data = serde_json::json!({
    "username": "createtest@example.com",
    "password": "password123",
    "fullName": "Create Test User",
    "organizationId": user.model.organization_id,
    "roleId": user.model.role_id
  });

  tracing::info!("🧪 Testing CREATE with permission");
  user.login(&mock.client).await;

  let resp = mock
    .client
    .post("/users")
    .json(&create_data)
    .send()
    .await
    .expect("Failed to send POST request");

  let status = resp.status();
  tracing::info!("📝 CREATE response status: {}", status);

  if status.is_server_error() {
    let error_text = resp.text().await.expect("Failed to get error text");
    tracing::error!("💥 Server error response: {}", error_text);
  } else if status.is_success() {
    tracing::info!("✅ CREATE succeeded");
  } else {
    let error_text = resp.text().await.expect("Failed to get error text");
    tracing::warn!("⚠️ CREATE failed with status {}: {}", status, error_text);
  }

  assert_eq!(status, reqwest::StatusCode::CREATED, "Should be able to create with permission");
}

// Specific wildcard tests for user controller
#[tokio::test]
async fn test_user_wildcard_action_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");
  // Target in the same org as the operator (user update is org-scoped, see UserService::update).
  let target_user = TestUser::create_in_org(&db, user.model.organization_id)
    .await
    .expect("Failed to create target user");

  // Every route gate plus a manager relation on the one target row. Taking the organization as the
  // object is the `organization:<id>#user_manager` tuple.
  ap_test_utils::grant_wildcard_action_permission(&db, &user, "user", Some(target_user.model.id))
    .await
    .expect("Failed to grant wildcard action permission on user");
  ap_test_utils::grant_org_scope(&db, &user, user.model.organization_id, "user_manager")
    .await
    .expect("Failed to grant the organization's user-manager tier");

  let login_resp = user.login(&mock.client).await;
  assert_eq!(login_resp.status(), reqwest::StatusCode::OK, "User login should succeed");

  // Test that user can perform all CRUD operations on the specific target user
  let resp = mock
    .client
    .get(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send GET request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow read");

  let new_user_data = serde_json::json!({
    "username": "wildcard-test@example.com",
    "password": "password123",
    "fullName": "Wildcard Test User",
    "organizationId": user.model.organization_id,
    "roleId": user.model.role_id
  });

  let resp = mock
    .client
    .post("/users")
    .json(&new_user_data)
    .send()
    .await
    .expect("Failed to send POST request");
  assert_eq!(resp.status(), reqwest::StatusCode::CREATED, "Wildcard action should allow create");

  let update_data = serde_json::json!({
    "fullName": "Updated via Wildcard"
  });

  let resp = mock
    .client
    .patch(&format!("/users/{}", target_user.model.id))
    .json(&update_data)
    .send()
    .await
    .expect("Failed to send PATCH request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow update");
}

#[tokio::test]
async fn test_user_wildcard_object_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");
  let target_user1 = TestUser::create(&db).await.expect("Failed to create target user 1");
  let target_user2 = TestUser::create(&db).await.expect("Failed to create target user 2");

  // Grant wildcard object permission for read action only (object: '*')
  ap_test_utils::grant_wildcard_object_permission(&db, &user, "user", vec!["read".to_string()])
    .await
    .expect("Failed to grant wildcard object permission");

  let login_resp = user.login(&mock.client).await;
  assert_eq!(login_resp.status(), reqwest::StatusCode::OK, "User login should succeed");

  // Test that user can read any user with wildcard object permission
  let resp = mock
    .client
    .get(&format!("/users/{}", target_user1.model.id))
    .send()
    .await
    .expect("Failed to send GET request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard object should allow read on any user");

  let resp = mock
    .client
    .get(&format!("/users/{}", target_user2.model.id))
    .send()
    .await
    .expect("Failed to send GET request");
  assert_eq!(
    resp.status(),
    reqwest::StatusCode::OK,
    "Wildcard object should allow read on any other user"
  );

  // Test that other actions are still forbidden (only read was granted)
  let update_data = serde_json::json!({
    "fullName": "Should Not Update"
  });

  let resp = mock
    .client
    .patch(&format!("/users/{}", target_user1.model.id))
    .json(&update_data)
    .send()
    .await
    .expect("Failed to send PATCH request");
  assert_eq!(
    resp.status(),
    reqwest::StatusCode::FORBIDDEN,
    "Wildcard object should not allow update without update permission"
  );
}

#[tokio::test]
async fn test_user_list_filtered_by_permission() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");
  let allowed_user = TestUser::create(&db).await.expect("Failed to create allowed user");
  let denied_user = TestUser::create(&db).await.expect("Failed to create denied user");

  // Grant read permission for service and specific user only
  ap_test_utils::grant_service(&db, &user, "user", vec!["read".to_string()])
    .await
    .expect("Failed to grant the user route gate");
  ap_test_utils::grant_object(
    &db,
    &user,
    "user",
    &allowed_user.model.id.to_string(),
    vec!["read".to_string()],
  )
  .await
  .expect("Failed to grant the per-row tier");

  // Login as the user
  user.login(&mock.client).await;

  // List users - should only see the allowed user (and possibly self)
  let resp = mock.client.get("/users").send().await.expect("Failed to send GET request");

  assert_eq!(resp.status(), reqwest::StatusCode::OK);

  let user_list: List<UserListItem> = resp.json().await.expect("Failed to parse response");

  // Should contain allowed_user but not denied_user
  let response_json: serde_json::Value =
    serde_json::from_str(&serde_json::to_string(&user_list).unwrap()).unwrap();
  let items = response_json["items"].as_array().unwrap();
  let user_ids: Vec<i32> = items.iter().map(|u| u["id"].as_i64().unwrap() as i32).collect();
  assert!(user_ids.contains(&allowed_user.model.id));
  assert!(!user_ids.contains(&denied_user.model.id));
}

// Legacy tests for backwards compatibility (can be removed once all tests are migrated)
#[tokio::test]
async fn test_user_read_with_permission() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  // Grant read permission for both service and resource levels
  ap_test_utils::grant_service_and_resource_access(&db, &user, "user", vec!["read".to_string()], None)
    .await
    .expect("Failed to create access policy");

  // Login as the user
  user.login(&mock.client).await;

  // Should be able to read target user
  let resp = mock
    .client
    .get(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send GET request");

  assert_eq!(resp.status(), reqwest::StatusCode::OK);

  let user_data: GetUser = resp.json().await.expect("Failed to parse response");
  assert_eq!(user_data.id, target_user.model.id);
}

#[tokio::test]
async fn test_user_read_without_permission() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let user = TestUser::create(&db).await.expect("Failed to create test user");
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  // Do not grant any permission

  // Login as the user
  user.login(&mock.client).await;

  // Should be forbidden to read target user
  let resp = mock
    .client
    .get(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send GET request");

  assert_eq!(resp.status(), reqwest::StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn test_admin_user_bypasses_restrictions() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let admin_user = TestUser::create_admin(&db).await.expect("Failed to create admin user");
  let target_user = TestUser::create(&db).await.expect("Failed to create target user");

  tracing::info!(
    "🧪 Created admin user with ID: {}, is_admin: {}",
    admin_user.model.id,
    admin_user.model.is_admin
  );
  tracing::info!("🎯 Target user ID: {}", target_user.model.id);

  // The administrator bypass is the `flagged` branch of `platform:root#superuser`, that is
  // `users.is_admin` itself. There is no row to plant, so nothing is seeded.

  // Login as admin
  let login_resp = admin_user.login(&mock.client).await;
  tracing::info!("🔑 Admin login response status: {}", login_resp.status());
  assert_eq!(login_resp.status(), reqwest::StatusCode::OK, "Admin login should succeed");

  // Check /me endpoint
  let me_resp = mock.client.get("/me").send().await.expect("Failed to check login status");
  let me_status = me_resp.status();
  tracing::info!("👤 /me endpoint response status: {}", me_status);

  if me_status == reqwest::StatusCode::OK {
    let me_data: serde_json::Value = me_resp.json().await.expect("Failed to parse /me response");
    tracing::info!("👤 /me response data: {}", me_data);
  }

  assert_eq!(me_status, reqwest::StatusCode::OK, "/me endpoint should work for admin");

  // Should be able to read any user as admin
  tracing::info!("🧪 Testing admin READ on target user ID: {}", target_user.model.id);
  let resp = mock
    .client
    .get(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send GET request");

  tracing::info!("📖 Admin READ response status: {}", resp.status());
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Admin should bypass permissions");
}

#[tokio::test]
async fn test_wildcard_action_permissions() {
  // Full-CRUD wildcard test honoring the user resource's split authorization model:
  // read/create/list are gated by the `user` service policy, while update/delete additionally
  // require an org-scoped `org:user` policy and a same-org target.
  let mock = Mock::new().await;
  let db = infra::db::connect().await;

  let operator = TestUser::create(&db).await.expect("Failed to create operator");
  let target_user = TestUser::create_in_org(&db, operator.model.organization_id)
    .await
    .expect("Failed to create target user");

  ap_test_utils::grant_wildcard_action_permission(&db, &operator, "user", Some(target_user.model.id))
    .await
    .expect("Failed to grant wildcard action on user");
  ap_test_utils::grant_org_scope(&db, &operator, operator.model.organization_id, "user_manager")
    .await
    .expect("Failed to grant the organization's user-manager tier");

  operator.login(&mock.client).await;

  let resp = mock
    .client
    .get(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send GET request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow read");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let resp = mock
    .client
    .post("/users")
    .json(&serde_json::json!({
      "username": format!("wildcard-action-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "Wildcard Action Test User",
      "organizationId": operator.model.organization_id,
      "roleId": operator.model.role_id
    }))
    .send()
    .await
    .expect("Failed to send POST request");
  assert_eq!(resp.status(), reqwest::StatusCode::CREATED, "Wildcard action should allow create");

  let resp = mock
    .client
    .patch(&format!("/users/{}", target_user.model.id))
    .json(&serde_json::json!({ "fullName": "Updated via Wildcard Action" }))
    .send()
    .await
    .expect("Failed to send PATCH request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow update");

  let resp = mock.client.get("/users").send().await.expect("Failed to send GET request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow list");

  let resp = mock
    .client
    .delete(&format!("/users/{}", target_user.model.id))
    .send()
    .await
    .expect("Failed to send DELETE request");
  assert_eq!(resp.status(), reqwest::StatusCode::OK, "Wildcard action should allow delete");
}

#[tokio::test]
async fn test_wildcard_object_permissions() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_user1 = TestUser::create(&db).await.expect("Failed to create target user 1");
  let target_user2 = TestUser::create(&db).await.expect("Failed to create target user 2");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "username": format!("wildcard-object-{}@example.com", random_suffix),
      "password": "password123",
      "fullName": "Wildcard Object Test User",
      "organizationId": target_user1.model.organization_id,
      "roleId": target_user1.model.role_id
    }),
    update_data: serde_json::json!({
      "fullName": "Updated via Wildcard Object"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "user",
    base_url:  "/users",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite
    .test_wildcard_object_permissions(&mock, target_user1.model.id, target_user2.model.id)
    .await;
}

/// Writes one sign-in attempt for `user_id` and returns its identifier.
async fn seed_access_log(db: &DatabaseConnection, user_id: i32) -> i32 {
  AccessLogs::insert(entity::access_logs::ActiveModel {
    user_id: Set(Some(user_id)),
    method: Set(entity::access_logs::AccessMethod::Password),
    code: Set(entity::access_logs::AccessResultCode::Success),
    ip_address: Set("127.0.0.1".to_owned()),
    user_agent: Set("deletion-test".to_owned()),
    os_family: Set("deletion-test".to_owned()),
    device_family: Set("deletion-test".to_owned()),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("Failed to seed an access log")
  .last_insert_id
}

/// The environment a request arrives with. A ban that names an account leaves every environment
/// column at its wildcard, so the ip it is asked about is not what decides the answer.
fn arriving_from(ip: &str) -> UserEnvironment {
  UserEnvironment {
    ip_address: ip.to_owned(),
    user_agent: "ban-removal-test".to_owned(),
    os_family: "ban-removal-test".to_owned(),
    device_family: "ban-removal-test".to_owned(),
    ..Default::default()
  }
}

/// Writes one live ban on `user_id`, issued by `issuer`, and returns its identifier.
async fn seed_ban(db: &DatabaseConnection, user_id: i32, issuer: i32) -> i32 {
  Bans::insert(entity::bans::ActiveModel {
    user_id: Set(Some(user_id)),
    created_by: Set(Some(issuer)),
    reason: Set(Some("issued by an admin".into())),
    ..Default::default()
  })
  .exec(db)
  .await
  .expect("Failed to seed a ban")
  .last_insert_id
}
