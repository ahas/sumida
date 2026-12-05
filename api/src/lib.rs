/// Relational Zanzibar — compiled, boot-validated, and the only evaluator there is. Nothing on a
/// request path decides authorization anywhere else.
pub mod authz;
pub mod capability;
pub mod controller;
pub mod layer;
/// The doc fragment describing the routes this build sets up. A consumer merges it into its own docs.
#[cfg(feature = "openapi")]
pub mod openapi;
pub mod service;
pub mod util;

use axum::Router;
pub use capability::Capability;
use controller::ApiController;
use controller::prelude::*;
use sea_orm::DatabaseConnection;

pub trait SumidaState: Clone + Send + Sync + 'static {
  fn db(&self) -> &DatabaseConnection;
}

pub struct Sumida<'a, StateT>
where
  StateT: SumidaState,
{
  pub state: Option<&'a StateT>,
}

impl<'a, StateT> Sumida<'a, StateT>
where
  StateT: SumidaState,
{
  /// Registers this product's permission rules while building the router.
  ///
  /// sumida carries only its own rules. What the product's rules are is for the product to say, and
  /// this is where it says it: the one call every product must make, so leaving it out does not
  /// compile. A product with no rules of its own passes `&[]` ("none" must not look like "forgot").
  ///
  /// Registration must come **before the registry is first read**. Where the wiring runs boot
  /// validation before the router is built, call `Authz::install_rules` once more ahead of it;
  /// calling it several times with the same slice is not an error.
  ///
  /// # Panics
  ///
  /// Panics if another rule set is already registered or the registry has already been read. Both
  /// mean "which rules this process decides by depends on call order", which is a wiring mistake,
  /// not a runtime state: the same kind of failure as leaving out `set_state`.
  pub fn new(rules: &'static [authz::registry::RuleFile]) -> Self {
    if let Err(error) = authz::Authz::install_rules(rules) {
      panic!("[SumidaRouter]: {error}");
    }
    Self { state: None }
  }

  pub fn set_state(mut self, state: &'a StateT) -> Self {
    self.state = Some(state);
    self
  }

  pub fn router(self) -> Router<StateT> {
    let state = self.state.expect("[SumidaRouter]: state must be set");

    let access_log_controller = AccessLogController::<StateT>::new();
    let relation_tuple_controller = RelationTupleController::<StateT>::new();
    let authz_controller = AuthzController::<StateT>::new();
    let api_key_controller = ApiKeyController::<StateT>::new();
    let dashboard_monitoring_controller = DashboardMonitoringController::<StateT>::new();
    let dashboard_overview_controller = DashboardOverviewController::<StateT>::new();
    let org_controller = OrganizationController::<StateT>::new();
    let role_controller = RoleController::<StateT>::new();
    let auth_session_controller = AuthSessionController::<StateT>::new();
    let auth_token_controller = AuthTokenController::<StateT>::new();
    let me_controller = MeController::<StateT>::new();
    let user_controller = UserController::<StateT>::new();
    let ban_controller = BanController::<StateT>::new();
    let user_invitation_controller = UserInvitationController::<StateT>::new();
    let user_verification_controller = UserVerificationController::<StateT>::new();
    #[cfg(feature = "mail-form")]
    let mail_form_controller = MailFormController::<StateT>::new();

    // File System (feature = "file")
    #[cfg(feature = "file")]
    let file_controller = FileController::<StateT>::new();

    // Membership / Billing System (feature = "membership")
    #[cfg(feature = "membership")]
    let plan_controller = PlanController::<StateT>::new();
    #[cfg(feature = "membership")]
    let subscription_controller = SubscriptionController::<StateT>::new();
    #[cfg(feature = "membership")]
    let credit_controller = CreditController::<StateT>::new();
    #[cfg(feature = "membership")]
    let entitlement_controller = EntitlementController::<StateT>::new();
    #[cfg(feature = "membership")]
    let purchase_controller = PurchaseController::<StateT>::new();
    #[cfg(feature = "membership")]
    let payment_controller = PaymentController::<StateT>::new();
    #[cfg(feature = "membership")]
    let coupon_controller = CouponController::<StateT>::new();

    // Board System (feature = "board")
    #[cfg(feature = "board")]
    let board_group_controller = BoardGroupController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_controller = BoardController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_topic_controller = BoardTopicController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_post_controller = BoardPostController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_post_reaction_controller = BoardPostReactionController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_post_report_controller = BoardPostReportController::<StateT>::new();
    #[cfg(feature = "board")]
    let board_files_controller = BoardFileController::<StateT>::new();

    // Core (always mounted) plus the capability lookup endpoint.
    #[allow(unused_mut)]
    let mut router = Router::new()
      .route("/capabilities", axum::routing::get(capabilities_handler))
      .nest("/access-logs", access_log_controller.router(state))
      .nest("/relation-tuples", relation_tuple_controller.router(state))
      .nest("/authz", authz_controller.router(state))
      .nest("/api-keys", api_key_controller.router(state))
      .nest("/dashboard/monitoring", dashboard_monitoring_controller.router(state))
      .nest("/dashboard", dashboard_overview_controller.router(state))
      .nest(controller::ban::MOUNT, ban_controller.router(state))
      .nest(controller::organization::MOUNT, org_controller.router(state))
      .nest(controller::role::MOUNT, role_controller.router(state))
      .nest(controller::auth::session::MOUNT, auth_session_controller.router(state))
      .nest(controller::auth::token::MOUNT, auth_token_controller.router(state))
      .nest(controller::me::MOUNT, me_controller.router(state))
      .nest(controller::user::MOUNT, user_controller.router(state))
      .nest(controller::user_invitation::MOUNT, user_invitation_controller.router(state))
      .nest(controller::user_verification::MOUNT, user_verification_controller.router(state));

    // Mail Form (feature = "mail-form")
    #[cfg(feature = "mail-form")]
    {
      router = router.nest("/mail-forms", mail_form_controller.router(state));
    }

    // Board System (feature = "board")
    #[cfg(feature = "board")]
    {
      router = router
        .nest("/boards", board_controller.router(state))
        .nest("/board-groups", board_group_controller.router(state))
        .nest("/board-topics", board_topic_controller.router(state))
        .nest("/board-posts", board_post_controller.router(state))
        .nest("/board-post-reactions", board_post_reaction_controller.router(state))
        .nest("/board-post-reports", board_post_report_controller.router(state))
        .nest("/board-files", board_files_controller.router(state));
    }

    // Membership / Billing System (feature = "membership")
    #[cfg(feature = "membership")]
    {
      router = router
        .nest("/membership-plans", plan_controller.router(state))
        .nest("/subscriptions", subscription_controller.router(state))
        .nest("/credits", credit_controller.router(state))
        .nest("/entitlements", entitlement_controller.router(state))
        .nest("/membership-purchases", purchase_controller.router(state))
        .nest("/payments", payment_controller.router(state))
        .nest("/coupons", coupon_controller.router(state));
    }

    // File System (feature = "file")
    #[cfg(feature = "file")]
    {
      router = router.nest("/files", file_controller.router(state));
    }

    router
  }
}

/// The capabilities enabled in this build. Clients use it to gate per-feature UI.
async fn capabilities_handler() -> axum::Json<Vec<&'static Capability>> {
  axum::Json(capability::enabled())
}

// `Default` is left out on purpose. With it, `Sumida::default()` could skip rule registration, and
// "a product that forgets to register its rules does not compile" would no longer hold.
