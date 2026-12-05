use e2e::prelude::*;

#[tokio::test]
async fn test_organization_read_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_read_permission(&mock, target_org.model.id).await;
}

#[tokio::test]
async fn test_organization_create_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let _target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_create_permission(&mock).await;
}

#[tokio::test]
async fn test_organization_update_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_update_permission(&mock, target_org.model.id).await;
}

#[tokio::test]
async fn test_organization_delete_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_delete_permission(&mock, target_org.model.id).await;
}

#[tokio::test]
async fn test_organization_list_permissions_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let _target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_list_permission(&mock).await;
}

#[tokio::test]
async fn test_organization_admin_bypass_comprehensive() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("TestOrg-{}", random_suffix),
      "description": "Test organization for permission testing"
    }),
    update_data: serde_json::json!({
      "description": "Updated test organization description"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_admin_bypass(&mock, target_org.model.id).await;
}

// The definitions covered here have no per-object block. Blocking is a property of the rules, and the
// `blocked` relation expressing it is declared only by the three board definitions
// (`board_group`/`board`/`board_post`). A block test on a definition that cannot block would only pretend.
// Block precedence itself is held by `api/tests/board.rs::test_board_block_precedence_comprehensive`.

#[tokio::test]
async fn test_organization_wildcard_action_permissions() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org = TestOrg::create(&db).await.expect("Failed to create target organization");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("wildcard-action-{}", random_suffix),
      "description": "Wildcard Action Test Organization"
    }),
    update_data: serde_json::json!({
      "description": "Updated via Wildcard Action"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite.test_wildcard_action_permissions(&mock, target_org.model.id).await;
}

#[tokio::test]
async fn test_organization_wildcard_object_permissions() {
  let mock = Mock::new().await;
  let db = infra::db::connect().await;
  let target_org1 = TestOrg::create(&db).await.expect("Failed to create target organization 1");
  let target_org2 = TestOrg::create(&db).await.expect("Failed to create target organization 2");

  let random_suffix = api::util::random::generate_url_safe_string(8).unwrap();
  let crud_data = CrudTestData {
    create_data: serde_json::json!({
      "name": format!("wildcard-object-{}", random_suffix),
      "description": "Wildcard Object Test Organization"
    }),
    update_data: serde_json::json!({
      "description": "Updated via Wildcard Object"
    }),
  };

  let config = PermissionTestConfig {
    namespace: "organization",
    base_url:  "/organizations",
  };

  let test_suite = PermissionTestSuite::new(config, crud_data);
  test_suite
    .test_wildcard_object_permissions(&mock, target_org1.model.id, target_org2.model.id)
    .await;
}

/// Concurrent writes to the organization tree must not deadlock.
///
/// Every write to `organizations` rebuilds the closure table whole, under an advisory lock. If that
/// lock were taken after the write instead of before it, two transactions removing different
/// organizations would hold each other's rows while each waited for the other's lock, and Postgres
/// would kill one of them — surfacing as a 500 on an ordinary delete. This drives enough of them at
/// once to cross, and asks that they all come back.
#[tokio::test]
async fn concurrent_organization_writes_do_not_deadlock() {
  use sea_orm::{EntityTrait, TransactionTrait};

  const WRITERS: usize = 8;

  let _mock = Mock::new().await;
  let db = infra::db::connect().await;

  let mut orgs = Vec::with_capacity(WRITERS);
  for _ in 0..WRITERS {
    orgs.push(TestOrg::create(&db).await.expect("seed an organization").model.id);
  }

  let mut writers = Vec::with_capacity(WRITERS);
  for id in orgs {
    let db = db.clone();
    writers.push(tokio::spawn(async move {
      let txn = db.begin().await?;
      entity::organizations::Entity::delete_by_id(id).exec(&txn).await?;
      txn.commit().await?;

      Ok::<_, sea_orm::DbErr>(id)
    }));
  }

  for writer in writers {
    let outcome = writer.await.expect("the writer task ran to completion");
    let id = outcome.expect("a concurrent organization delete must not be killed for deadlock");
    assert!(
      entity::organizations::Entity::find_by_id(id)
        .one(&db)
        .await
        .expect("read back")
        .is_none(),
      "organization {id} is still there after its delete committed",
    );
  }
}
