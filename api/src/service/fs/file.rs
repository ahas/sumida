use axum::body::Body;
use axum::http::Response;
use entity::fs::files::FileStatus;
use entity::prelude::*;
use error::SumidaError;
use infra::session::UserSession;
use sea_orm::ActiveValue::{NotSet, Unchanged};
use sea_orm::prelude::*;
use sea_orm::sea_query::{Asterisk, Expr, Func};
use sea_orm::{DeleteResult, IntoActiveValue, QuerySelect, Set, TransactionTrait};

use super::dto::*;
use crate::SumidaState;
use crate::authz::Authz;
use crate::authz::subject::SubjectSet;
use crate::authz::write::TupleFilter;
use crate::util::file_validation::{
  FileValidationConfig,
  FileValidator,
  is_inline_safe,
  resolve_mime_type,
};
use crate::util::filter::ConditionQuery;
use crate::util::pagination::Pagination;
use crate::util::storage::{Storage, SumidaStorage, attachment_disposition, harden_file_response};

/// The definition this service decides on (`namespace file service = file` in `schema.sz`).
const RESOURCE: &str = "file";

pub struct FileService<S: SumidaState> {
  state:   S,
  session: UserSession,
}

impl<S: SumidaState> FileService<S> {
  pub fn new(state: S, session: UserSession) -> Self {
    FileService { state, session }
  }

  /// The caller's set of authorization subjects. A secure API key is its own identity, so it does not
  /// expand into its owner's user/role/organization.
  fn subject(&self) -> SubjectSet {
    SubjectSet::of(&self.session)
  }

  fn default_query_with(query: Select<Files>) -> Select<Files> {
    query //
      .expr(Expr::col((entity::fs::files::Entity, Asterisk)))
      .left_join(Users)
  }

  /// The row scope is the one `file#view` predicate: the uploader (`owner`, derived from
  /// `files.user_id`), explicit shares (`viewer`) and organization managers stand together in a single
  /// line of the rules. The same predicate attaches to the list and to `get_stats`'s aggregate, so the
  /// two cannot split (G11).
  fn select(&self, query: Select<Files>) -> Result<Select<Files>, SumidaError> {
    Ok(Authz::filter(RESOURCE, "view", &self.subject(), Self::default_query_with(query))?)
  }

  /// The read scope first, the flat parameters inside it, and the condition tree last as one more
  /// conjunct. The sort key resolves through `FileFilter` 's own declaration.
  pub async fn list(
    &self,
    filter: FileFilter,
    conditions: ConditionQuery,
    pagination: Pagination,
  ) -> Result<(Vec<FileListItem>, u64), SumidaError> {
    use entity::fs::files::Column;

    let db = self.state.db();
    let mut query = conditions.apply::<FileFilter, _>(filter.apply(self.select(Files::find())?))?;
    let count = query.clone().select_only().column(Column::Uuid).count(db).await?;

    query = pagination.order_by_schema::<FileFilter, _>(query);
    query = pagination.paginate(query);

    let mut items: Vec<FileListItem> = query.into_partial_model().all(db).await?;
    // Expose the access-gated read-only path, never the raw storage URI.
    for item in &mut items {
      item.uri = Some(inline_uri(item.uuid));
    }

    Ok((items, count))
  }

  pub async fn get(&self, uuid: Uuid) -> Result<Option<GetFile>, SumidaError> {
    let file = self
      .select(Files::find_by_id(uuid))?
      .into_partial_model::<GetFile>()
      .one(self.state.db())
      .await?;

    Ok(file.map(|mut f| {
      f.uri = Some(inline_uri(f.uuid));
      f
    }))
  }

  pub async fn upload(&self, mut data: UploadFile) -> Result<FileUploaded, SumidaError> {
    let db = self.state.db();

    // The stored type is the server's reading of the bytes, whatever the caller put in the DTO.
    data.file.mime_type = resolve_mime_type(&data.file.original_name, &data.file.bytes);

    // General-purpose upload validation: size/extension/MIME checks based on the global storage.upload limits.
    // (Unlike board uploads, there is no per-board policy, so the global limits apply. Even if the limits are empty,
    //  validate_mime_type always blocks dangerous MIME types (executables/scripts).)
    let upload_limits = &infra::settings::get().storage.upload;
    FileValidator::new(FileValidationConfig {
      can_upload_file:    true,
      max_file_size:      upload_limits.max_file_size,
      max_file_count:     0,
      allowed_file_types: upload_limits.allowed_file_types.clone(),
    })
    .validate_size(data.file.bytes.len())?
    .validate_extension(data.file.get_extension().as_deref())?
    .validate_mime_type(&data.file.mime_type)?
    .validate_content(&data.file.bytes)?;

    let file_dir = data.options.dir.clone();
    let file_hash = data.file.hash();
    let file_tags = data.options.tags.clone();
    let file_expires_at = data.options.expires_at.clone();
    let file_original_name = data.file.original_name.clone();

    let static_file = data.into_static_file();
    let storage = SumidaStorage::new();

    let file_uuid = Files::insert(entity::fs::files::ActiveModel {
      uuid: NotSet,
      uri: Set(Some(storage.get_uri(&static_file.get_path()))),
      dir: Set(file_dir),
      name: Set(static_file.name.clone()),
      original_name: Set(file_original_name.clone()),
      size: Set(static_file.bytes.len() as i64),
      mime_type: Set(static_file.mime_type.clone()),
      status: Set(FileStatus::Pending),
      user_id: Set(Some(self.session.profile.id)),
      expires_at: file_expires_at.into_active_value(),
      hash: Set(Some(file_hash)),
      tags: Set(file_tags),
      ..Default::default()
    })
    .exec(db)
    .await?
    .last_insert_id;

    let result = storage.store(static_file).await;

    Files::update(entity::fs::files::ActiveModel {
      uuid: Unchanged(file_uuid),
      status: Set(if result.is_ok() { FileStatus::Temporary } else { FileStatus::Error }),
      ..Default::default()
    })
    .exec(db)
    .await?;

    result?;

    // The uploader's ownership is not planted as a separate policy row. `file#owner` derives from the
    // `files.user_id` just `Set`, so no second copy exists to drift from the stored row.
    Ok(FileUploaded { uuid: file_uuid })
  }

  pub async fn download(&self, uuid: Uuid) -> Result<Response<Body>, SumidaError> {
    let Some(file) = self.select(Files::find_by_id(uuid))?.one(self.state.db()).await? else {
      return Err(SumidaError::NoData("File".to_string(), uuid.to_string()));
    };
    let storage = SumidaStorage::new();
    let response = storage.download(file.into(), true).await?;

    Ok(response)
  }

  /// Serve a file for inline rendering (e.g. a tiptap `<img>` / preview) with
  /// `Content-Disposition: inline` and the stored content-type, when that type is one a browser renders
  /// without running script. Any other type — HTML, SVG, XML, script — is handed over as an
  /// `application/octet-stream` attachment instead, so no upload runs on the API's origin.
  /// Authorization: a board-attached file follows its post's read gate; an unattached/generic file
  /// requires `file:read`.
  pub async fn inline(&self, uuid: Uuid) -> Result<Response<Body>, SumidaError> {
    let txn = self.state.db().begin().await?;
    let Some(file) = Files::find_by_id(uuid).one(&txn).await? else {
      return Err(SumidaError::NoData("File".to_string(), uuid.to_string()));
    };
    self.authorize_inline(&file, &txn).await?;
    txn.commit().await?;

    use axum::http::{StatusCode, header};
    use tokio_util::io::ReaderStream;

    let storage = SumidaStorage::new();
    let path = file.get_path();
    let stream = storage.stream(&path).await?;
    let size = storage.get_file_size(&path).await?;
    let body = Body::from_stream(ReaderStream::new(stream));

    let (content_type, disposition) = if is_inline_safe(&file.mime_type) {
      (file.mime_type.clone(), "inline".to_string())
    } else {
      ("application/octet-stream".to_string(), attachment_disposition(&file.original_name))
    };

    harden_file_response(Response::builder(), &content_type)
      .status(StatusCode::OK)
      .header(header::CONTENT_TYPE, content_type)
      .header(header::CONTENT_LENGTH, size.to_string())
      .header(header::CONTENT_DISPOSITION, disposition)
      .body(body)
      .map_err(|_| SumidaError::InternalServerError("Failed to create response".into()))
  }

  /// Visibility gate for [`Self::inline`].
  async fn authorize_inline<C: sea_orm::ConnectionTrait>(
    &self,
    file: &entity::fs::files::Model,
    db: &C,
  ) -> Result<(), SumidaError> {
    // A file attached to a board post inherits that post's content visibility. (feature = "board")
    // With the board feature off there is no board_files junction and no file is attached, so this
    // falls back to the generic path.
    #[cfg(feature = "board")]
    {
      use entity::bps::board_files::Column as BoardFileColumn;
      use sea_orm::QueryFilter;

      let attached = BoardFiles::find()
        .filter(BoardFileColumn::FileUuid.eq(file.uuid))
        .filter(BoardFileColumn::PostId.is_not_null())
        .one(db)
        .await?
        .and_then(|bf| bf.post_id);

      // An attached file is read exactly where its post is: the post's row scope, its password and
      // its content visibility, through the post service's own gate.
      if let Some(post_id) = attached {
        return crate::service::bps::board_post::BoardPostService::new(
          self.state.clone(),
          self.session.clone(),
        )
        .guard_attachment_read(post_id, db)
        .await;
      }
    }

    // Unattached/generic file: require `file:read` on the object.
    if self.select(Files::find_by_id(file.uuid))?.one(db).await?.is_some() {
      Ok(())
    } else {
      Err(SumidaError::NoAccessPermission)
    }
  }

  pub async fn delete(&self, uuid: Uuid, data: DeleteFile) -> Result<DeleteResult, SumidaError> {
    let txn = self.state.db().begin().await?;
    // The `view` scope also lets through files with only read permission. Deletion is authorized by
    // `remove`: not a different string but a separate permission with a different rule (G12).
    Authz::try_check(RESOURCE, uuid, "remove", &self.subject(), &txn).await?;

    let Some(file) = Files::find_by_id(uuid).one(&txn).await? else {
      return Err(SumidaError::NoData("File".to_string(), uuid.to_string()));
    };

    if data.hard {
      SumidaStorage::new().delete(&file.get_path()).await?;
    }

    let result = Files::delete_by_id(uuid).exec(&txn).await?;

    // Delete the share tuples on this file with it, so they do not outlive the file.
    Authz::revoke_unchecked(TupleFilter::object(RESOURCE, &uuid.to_string()), &txn).await?;

    txn.commit().await?;

    Ok(result)
  }

  pub async fn get_stats(
    &self,
    filter: super::dto::FileFilter,
  ) -> Result<super::dto::FileStats, SumidaError> {
    use entity::fs::files::Column;

    let db = self.state.db();
    // Aggregate over the same access-policy scope as list(). Aggregating without the scope would leak
    // the file metadata of other users the caller may not view into the totals and distributions.
    let base_query = filter.apply(self.select(Files::find())?);

    let total_result = base_query
      .clone()
      .select_only()
      .expr_as(Func::count(Expr::col(Column::Uuid)), "total_files")
      .expr_as(Func::sum(Expr::col(Column::Size)), "total_size")
      .into_tuple::<(i64, Option<i64>)>()
      .one(db)
      .await?;

    let (total_files, total_size) = total_result.unwrap_or((0, None));
    let total_size = total_size.unwrap_or(0);

    let mime_type_stats = base_query
      .clone()
      .select_only()
      .column(Column::MimeType)
      .expr_as(Func::count(Expr::col(Column::Uuid)), "count")
      .expr_as(Func::sum(Expr::col(Column::Size)), "total_size")
      .group_by(Column::MimeType)
      .into_tuple::<(String, i64, Option<i64>)>()
      .all(db)
      .await?
      .into_iter()
      .map(|(mime_type, count, size)| super::dto::FileMimeTypeStats {
        mime_type,
        count,
        total_size: size.unwrap_or(0),
      })
      .collect();

    let status_stats = base_query
      .clone()
      .select_only()
      .column(Column::Status)
      .expr_as(Func::count(Expr::col(Column::Uuid)), "count")
      .group_by(Column::Status)
      .into_tuple::<(String, i64)>()
      .all(db)
      .await?
      .into_iter()
      .map(|(status, count)| super::dto::FileStatusStats { status, count })
      .collect();

    Ok(super::dto::FileStats {
      total_files,
      total_size,
      by_mime_type: mime_type_stats,
      by_status: status_stats,
    })
  }
}
