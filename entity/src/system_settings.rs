use error::SumidaError;
use sea_orm::ActiveValue::*;
use sea_orm::IntoActiveModel;
use sea_orm::entity::prelude::*;
use serde::{Deserialize, Serialize};

/// Setting keys sumida itself owns. The authentication policy (failed-login lockout) is a base-layer
/// concern, so it lives here.
pub mod keys {
  pub const SECURITY_BAN_ENABLED: &str = "security.ban.enabled";
  pub const SECURITY_BAN_MAX_FAILED_ATTEMPTS: &str = "security.ban.max_failed_attempts";
  pub const SECURITY_BAN_FAILURE_RESET_AFTER: &str = "security.ban.failure_reset_after";
  pub const SECURITY_BAN_DURATION: &str = "security.ban.duration";
  pub const SECURITY_BAN_TARGET: &str = "security.ban.target";
}

/// System settings (operational key-value settings): the shared `system-settings` feature.
///
/// The key-value store of operational settings. This entity owns the schema and access helpers and only
/// the key constants sumida itself uses (the `keys` module). The key constants of services built on top
/// are owned by each consumer crate in its own `keys` module, and neither side knows the other's keys.
#[derive(Debug, Clone, PartialEq, Eq, EnumIter, Serialize, Deserialize, DeriveActiveEnum)]
#[sea_orm(rs_type = "String", db_type = "Enum", enum_name = "system_setting_data_type_enum")]
pub enum SystemSettingDataType {
  #[sea_orm(string_value = "string")]
  #[serde(rename = "string")]
  String,
  #[sea_orm(string_value = "integer")]
  #[serde(rename = "integer")]
  Integer,
  #[sea_orm(string_value = "number")]
  #[serde(rename = "number")]
  Number,
  #[sea_orm(string_value = "boolean")]
  #[serde(rename = "boolean")]
  Boolean,
  #[sea_orm(string_value = "duration_days")]
  #[serde(rename = "duration_days")]
  DurationDays,
  #[sea_orm(string_value = "json")]
  #[serde(rename = "json")]
  Json,
}

#[derive(Clone, Debug, PartialEq, DeriveEntityModel, Eq)]
#[sea_orm(table_name = "system_settings")]
pub struct Model {
  #[sea_orm(primary_key, auto_increment = false)]
  pub key:         String,
  #[sea_orm(column_type = "JsonBinary")]
  pub value:       Json,
  pub data_type:   SystemSettingDataType,
  pub label:       String,
  pub description: Option<String>,
  #[sea_orm(column_type = "JsonBinary", nullable)]
  pub min:         Option<Json>,
  #[sea_orm(column_type = "JsonBinary", nullable)]
  pub max:         Option<Json>,
  pub is_editable: bool,
  /// The group a setting belongs to: auth, execution, retention, storage, general. A row that declares
  /// none is general.
  pub category:    String,
  pub updated_at:  DateTimeUtc,
  pub updated_by:  Option<i32>,
}

#[derive(Copy, Clone, Debug, EnumIter, DeriveRelation)]
pub enum Relation {
  #[sea_orm(
    belongs_to = "super::users::Entity",
    from = "Column::UpdatedBy",
    to = "super::users::Column::Id",
    on_update = "Cascade",
    on_delete = "SetNull"
  )]
  UpdatedByUser,
}

impl ActiveModelBehavior for ActiveModel {}

impl Entity {
  pub async fn get_i64<C>(key: &str, db: &'_ C) -> Result<Option<i64>, SumidaError>
  where
    C: ConnectionTrait,
  {
    Ok(Self::find_by_id(key).one(db).await?.and_then(|m| m.value.as_i64()))
  }

  pub async fn get_bool<C>(key: &str, db: &'_ C) -> Result<Option<bool>, SumidaError>
  where
    C: ConnectionTrait,
  {
    Ok(Self::find_by_id(key).one(db).await?.and_then(|m| m.value.as_bool()))
  }

  pub async fn get_string<C>(key: &str, db: &'_ C) -> Result<Option<String>, SumidaError>
  where
    C: ConnectionTrait,
  {
    Ok(Self::find_by_id(key).one(db).await?.and_then(|m| m.value.as_str().map(String::from)))
  }

  /// Returns the JSON value as is. For a caller that knows the data type.
  pub async fn get_raw<C>(key: &str, db: &'_ C) -> Result<Option<Json>, SumidaError>
  where
    C: ConnectionTrait,
  {
    Ok(Self::find_by_id(key).one(db).await?.map(|m| m.value))
  }

  /// Updates the value. The `data_type` consistency check is done in the service layer.
  pub async fn set_value<C>(
    key: &str,
    value: Json,
    updated_by: Option<i32>,
    db: &'_ C,
  ) -> Result<(), SumidaError>
  where
    C: ConnectionTrait,
  {
    let Some(existing) = Self::find_by_id(key).one(db).await? else {
      return Err(SumidaError::NoData("SystemSetting".to_owned(), key.to_owned()));
    };
    if !existing.is_editable {
      return Err(SumidaError::Unsupported(format!("system setting `{key}` is not editable")));
    }
    let mut active = existing.into_active_model();
    active.value = Set(value);
    active.updated_by = Set(updated_by);
    active.updated_at = Set(chrono::Utc::now());
    Self::update(active).exec(db).await?;
    Ok(())
  }

  /// Creates it if missing (with default auto-registered metadata), updates it if present: idempotent.
  /// `set_value` is update-only (a new key is NoData), so a setting the server registers at runtime,
  /// such as a per-stage external job id, uses this (a new stage has no setting row for set_value).
  pub async fn upsert_value<C>(
    key: &str,
    value: Json,
    data_type: SystemSettingDataType,
    label: &str,
    updated_by: Option<i32>,
    db: &'_ C,
  ) -> Result<(), SumidaError>
  where
    C: ConnectionTrait,
  {
    // An auto-managed setting (such as a per-stage auto-registered key) bypasses the is_editable check
    // and is updated by the server directly: set_value refuses is_editable=false (no user edits), but the
    // server's automatic re-registration must be allowed.
    if let Some(existing) = Self::find_by_id(key).one(db).await? {
      let mut active = existing.into_active_model();
      active.value = Set(value);
      active.updated_by = Set(updated_by);
      active.updated_at = Set(chrono::Utc::now());
      Self::update(active).exec(db).await?;
      return Ok(());
    }
    let active = ActiveModel {
      key:         Set(key.to_owned()),
      value:       Set(value),
      data_type:   Set(data_type),
      label:       Set(label.to_owned()),
      description: Set(None),
      min:         Set(None),
      max:         Set(None),
      is_editable: Set(false),
      // An auto-registered setting declares no group, so the column default (general) applies.
      category:    NotSet,
      updated_at:  Set(chrono::Utc::now()),
      updated_by:  Set(updated_by),
    };
    Self::insert(active).exec(db).await?;
    Ok(())
  }
}
