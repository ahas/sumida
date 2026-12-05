use axum::Json;
use axum::http::StatusCode;
use axum::response::IntoResponse;
use entity::prelude::*;
use sea_orm::FromQueryResult;
use sea_orm::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value as JsonValue;

/// A single system setting response: the camelCase contract (shared by consuming services).
#[derive(Clone, Debug, Serialize, FromQueryResult)]
#[serde(rename_all = "camelCase")]
pub struct SystemSettingItem {
  pub key:         String,
  pub value:       JsonValue,
  pub data_type:   SystemSettingDataType,
  pub label:       String,
  pub description: Option<String>,
  pub min:         Option<JsonValue>,
  pub max:         Option<JsonValue>,
  pub is_editable: bool,
  /// The group a client uses to arrange the settings screen: auth, execution, retention, storage, general.
  pub category:    String,
  pub updated_at:  DateTimeUtc,
  pub updated_by:  Option<i32>,
}

impl IntoResponse for SystemSettingItem {
  fn into_response(self) -> axum::response::Response {
    Json(self).into_response()
  }
}

#[derive(Clone, Debug, Deserialize)]
pub struct UpdateSystemSettingRequest {
  pub value: JsonValue,
}

/// Update succeeded: a 200 with no body.
pub struct UpdateSystemSettingResult;

impl IntoResponse for UpdateSystemSettingResult {
  fn into_response(self) -> axum::response::Response {
    StatusCode::OK.into_response()
  }
}
