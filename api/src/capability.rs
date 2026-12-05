//! Compile-time capability registry.
//!
//! Each feature module registers itself with `inventory::submit!` only when its feature is on.
//! So `inventory::iter::<Capability>` returns exactly "the set of features enabled in this build" at
//! runtime. A service using sumida that submits `sumida::api::Capability` the same way is merged in at
//! link time.
use serde::Serialize;

#[derive(Debug, Clone, Serialize)]
pub struct Capability {
  /// Stable key (wire/client identifier). For example "board", "cloud".
  pub key:   &'static str,
  /// Owning group. For example "sumida", or the consuming service's name.
  pub group: &'static str,
  /// Human-readable label.
  pub label: &'static str,
}

inventory::collect!(Capability);

/// Every capability compiled into (that is, enabled in) this build.
pub fn enabled() -> Vec<&'static Capability> {
  inventory::iter::<Capability>.into_iter().collect()
}

/// Whether a given key is enabled.
pub fn has(key: &str) -> bool {
  inventory::iter::<Capability>.into_iter().any(|c| c.key == key)
}

// --- sumida's own feature capabilities (each registered only when its feature is on) ---
#[cfg(feature = "board")]
inventory::submit!(Capability {
  key:   "board",
  group: "sumida",
  label: "Board System",
});
#[cfg(feature = "file")]
inventory::submit!(Capability {
  key:   "file",
  group: "sumida",
  label: "File System",
});
#[cfg(feature = "membership")]
inventory::submit!(Capability {
  key:   "membership",
  group: "sumida",
  label: "Membership / Billing",
});
#[cfg(feature = "mail-form")]
inventory::submit!(Capability {
  key:   "mail-form",
  group: "sumida",
  label: "Mail Form",
});
