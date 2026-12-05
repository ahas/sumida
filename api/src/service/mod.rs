pub mod access_log;
pub mod api_key;
pub mod auth;
pub mod ban;
#[cfg(feature = "board")]
pub mod bps;
pub mod dashboard;
#[cfg(feature = "file")]
pub mod fs;
pub mod grants;
#[cfg(feature = "mail-form")]
pub mod mail_form;
pub mod me;
#[cfg(feature = "membership")]
pub mod membership;
pub mod monitoring;
pub mod organization;
pub mod relation_tuple;
pub mod role;
#[cfg(feature = "system-settings")]
pub mod system_settings;
pub mod user;
pub mod user_invitation;
pub mod user_verification;

pub mod prelude;

// Authorization is not handed down as a default implementation of a shared trait. Each service calls
// `Authz::filter` / `Authz::try_check` itself inside its own `select` / `ensure`.
//
// Definition and permission names differ per service, so there is no default implementation to share.
// Lifting them into type parameters would only bring them back down as strings at the call site, and
// add one more layer wrapping authorization in between.
