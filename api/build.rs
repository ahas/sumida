//! Leaves the type aliases the doc-derive macro reads.
//!
//! The derive reads a field's type by **syntax** alone. `DateTimeUtc` is the name sea-orm gives a chrono
//! type, so unless that fact is stated once here, every timestamp field would need "string, date-time"
//! written by hand, and that handwriting could drift from the field's type.
//!
//! A build that makes no docs does nothing here.
fn main() {
  #[cfg(feature = "openapi")]
  utoipa_config::Config::new()
    .alias_for("DateTimeUtc", "chrono::DateTime<chrono::Utc>")
    .write_to_file();
}
