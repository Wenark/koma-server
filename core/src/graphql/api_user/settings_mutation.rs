use std::collections::BTreeMap;
use std::sync::Arc;

use async_graphql::{Context, Error, InputObject, Object, Result, SimpleObject};
use serde_json::Value;

use crate::config::ServerConfig;
use crate::graphql::auth::UserPermission;
use crate::graphql::context::{db_connection, gql_user, require_user_id};
use crate::graphql::directives::RequireAuth;
use crate::source::SourceRegistry;
use crate::user::settings;

use super::settings_types::{
    PartialSettingsTypeInput, SettingsType, load_settings, partial_settings_to_map,
};

#[derive(Clone, Debug, InputObject)]
pub struct SetSettingsInput {
    pub client_mutation_id: Option<String>,
    pub settings: PartialSettingsTypeInput,
}

#[derive(Clone, Debug, SimpleObject)]
pub struct SetSettingsPayload {
    pub client_mutation_id: Option<String>,
    pub settings: Box<SettingsType>,
}

#[derive(Clone, Debug, Default, InputObject)]
pub struct ResetSettingsInput {
    pub client_mutation_id: Option<String>,
}

#[derive(Clone, Debug, SimpleObject)]
pub struct ResetSettingsPayload {
    pub client_mutation_id: Option<String>,
    pub settings: Box<SettingsType>,
}

#[derive(Default)]
pub struct SettingsMutationRoot;

#[Object]
impl SettingsMutationRoot {
    #[graphql(guard = "RequireAuth", directive = RequireAuth::apply())]
    async fn set_settings(
        &self,
        ctx: &Context<'_>,
        input: SetSettingsInput,
    ) -> Result<SetSettingsPayload> {
        let SetSettingsInput {
            client_mutation_id,
            settings,
        } = input;
        let values = partial_settings_to_map(&settings);
        drop(settings);
        let mut validation_errors = settings::settings_validate_values(&values, Some(true));
        validation_errors.extend(settings::validate_values(&values, Some(true)));
        if !validation_errors.is_empty() {
            return Err(Error::new(format!(
                "Validation errors: {}",
                validation_errors.join("; ")
            )));
        }
        Ok(SetSettingsPayload {
            client_mutation_id,
            settings: Box::pin(change_settings(ctx, Some(&values))).await?,
        })
    }

    #[graphql(guard = "RequireAuth", directive = RequireAuth::apply())]
    async fn reset_settings(
        &self,
        ctx: &Context<'_>,
        input: ResetSettingsInput,
    ) -> Result<ResetSettingsPayload> {
        Ok(ResetSettingsPayload {
            client_mutation_id: input.client_mutation_id,
            settings: Box::pin(change_settings(ctx, None)).await?,
        })
    }
}

async fn snapshot_user_settings(
    conn: &crate::db::Connection,
    user_id: i64,
) -> std::result::Result<Vec<(String, String)>, crate::user::Error> {
    let mut rows = conn
        .query(
            "SELECT key, value FROM usersettings WHERE user_id = ?1",
            (user_id,),
        )
        .await?;
    let mut snapshot = Vec::new();
    while let Some(row) = rows.next().await? {
        snapshot.push((row.get::<String>(0)?, row.get::<String>(1)?));
    }
    Ok(snapshot)
}

async fn restore_user_settings(
    conn: &crate::db::Connection,
    user_id: i64,
    snapshot: &[(String, String)],
) -> std::result::Result<(), crate::user::Error> {
    crate::db::in_scope(conn, async |conn| {
        conn.execute("DELETE FROM usersettings WHERE user_id = ?1", (user_id,))
            .await?;
        for (key, value) in snapshot {
            conn.execute(
                "INSERT INTO usersettings (user_id, key, value) VALUES (?1, ?2, ?3)",
                (user_id, key.as_str(), value.as_str()),
            )
            .await?;
        }
        Ok::<_, crate::user::Error>(())
    })
    .await
}

async fn change_settings(
    ctx: &Context<'_>,
    values: Option<&BTreeMap<String, Value>>,
) -> Result<Box<SettingsType>> {
    let user_id = require_user_id(ctx)?;
    let user = gql_user(ctx)?;
    let conn = db_connection(ctx).await?;
    let config = if user
        .require_permissions(&[UserPermission::ManageSettings])
        .is_ok()
    {
        Some(Arc::clone(ctx.data::<Arc<ServerConfig>>()?))
    } else {
        None
    };
    let sources = ctx.data_opt::<Arc<SourceRegistry>>().cloned();
    let previous = if config.is_some() {
        Some(
            snapshot_user_settings(&conn, i64::from(user_id))
                .await
                .map_err(Error::from)?,
        )
    } else {
        None
    };
    crate::db::in_scope(&conn, async |conn| {
        if let Some(values) = values {
            settings::apply_moved_settings_to_user(conn, i64::from(user_id), values).await?;
        } else {
            settings::reset_moved_user_settings(conn, i64::from(user_id)).await?;
        }
        Ok::<_, crate::user::Error>(())
    })
    .await
    .map_err(Error::from)?;
    if let Some(config_arc) = &config {
        let cfg = Arc::clone(config_arc);
        let src = sources.clone();
        let vals = values.cloned();
        let config_result = tokio::task::spawn_blocking(move || {
            settings::with_host_refresh(&cfg, src.as_deref(), || match &vals {
                Some(vals) => settings::settings_update_all(&cfg, vals),
                None => cfg.reset(),
            })
        })
        .await
        .map_err(|err| Error::new(err.to_string()))
        .and_then(|res| res.map_err(Error::from));
        if let Err(err) = config_result {
            if let Some(snapshot) = previous.as_deref()
                && let Err(rollback_err) =
                    restore_user_settings(&conn, i64::from(user_id), snapshot).await
            {
                eprintln!(
                    "Warning: failed to roll back user settings for user {user_id}: {rollback_err}"
                );
            }
            return Err(err);
        }
    }
    Ok(Box::new(
        load_settings(&conn, config.as_deref(), user_id).await,
    ))
}
