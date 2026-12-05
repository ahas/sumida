use sea_orm_migration::prelude::*;

use super::helper::attach_timestamp_auto_update;

/// system_settings: the shared operational key-value settings table (feature "system-settings").
///
/// One value is one row. `category` is the axis the screen groups settings by, and is fixed per key,
/// so the migration planting the key sets it too. sumida's own keys are planted here, and the keys of
/// services built on top are planted by their own migrations.
///
/// It references users through `updated_by`, so in a consumer's Migrator it goes after sumida's init.
#[derive(DeriveMigrationName)]
pub struct Migration;

#[async_trait::async_trait]
impl MigrationTrait for Migration {
  async fn up(&self, manager: &SchemaManager) -> Result<(), DbErr> {
    let db = manager.get_connection();

    db.execute_unprepared(
      r#"
      CREATE TYPE system_setting_data_type_enum AS ENUM
        ('string','integer','number','boolean','duration_days','json');

      CREATE TABLE system_settings (
        key         TEXT PRIMARY KEY,
        value       JSONB NOT NULL DEFAULT 'null'::jsonb,
        data_type   system_setting_data_type_enum NOT NULL,
        label       TEXT NOT NULL DEFAULT '',
        description TEXT,
        min         JSONB,
        max         JSONB,
        is_editable BOOLEAN NOT NULL DEFAULT TRUE,
        category    TEXT NOT NULL DEFAULT 'general',
        updated_at  TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
        updated_by  INTEGER REFERENCES users(id) ON UPDATE CASCADE ON DELETE SET NULL
      );
      "#,
    )
    .await?;

    attach_timestamp_auto_update(db, "system_settings").await?;

    // Seeds for sumida's own settings (authentication policy).
    db.execute_unprepared(
      r#"
      INSERT INTO system_settings
        (key, value, data_type, label, description, min, max, is_editable, category) VALUES
        ('security.ban.enabled', 'true'::jsonb, 'boolean',
         'system_settings.security.ban.enabled.label',
         'system_settings.security.ban.enabled.description',
         NULL, NULL, true, 'auth'),
        ('security.ban.max_failed_attempts', '10'::jsonb, 'integer',
         'system_settings.security.ban.max_failed_attempts.label',
         'system_settings.security.ban.max_failed_attempts.description',
         '1'::jsonb, '1000'::jsonb, true, 'auth'),
        ('security.ban.failure_reset_after', '"none"'::jsonb, 'string',
         'system_settings.security.ban.failure_reset_after.label',
         'system_settings.security.ban.failure_reset_after.description',
         NULL, NULL, true, 'auth'),
        ('security.ban.duration', '"forever"'::jsonb, 'string',
         'system_settings.security.ban.duration.label',
         'system_settings.security.ban.duration.description',
         NULL, NULL, true, 'auth'),
        ('security.ban.target', '"ip"'::jsonb, 'string',
         'system_settings.security.ban.target.label',
         'system_settings.security.ban.target.description',
         NULL, NULL, true, 'auth')
      "#,
    )
    .await?;

    Ok(())
  }

  async fn down(&self, manager: &SchemaManager) -> Result<(), DbErr> {
    let db = manager.get_connection();
    db.execute_unprepared("DROP TABLE IF EXISTS system_settings CASCADE;").await?;
    db.execute_unprepared("DROP TYPE IF EXISTS system_setting_data_type_enum;").await?;
    Ok(())
  }
}
