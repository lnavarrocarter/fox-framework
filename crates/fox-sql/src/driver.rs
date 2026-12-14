//! The supported drivers. The trait is sealed: only PostgreSQL and
//! MySQL/MariaDB implement it.

use crate::{SqlConfig, SqlError};
use futures_core::future::BoxFuture;
use sqlx::{Pool, migrate::Migrator, pool::PoolOptions};

mod sealed {
    pub trait Sealed {}
}

/// Connect options of a driver.
pub type ConnectOptions<D> = <<D as sqlx::Database>::Connection as sqlx::Connection>::Options;

/// A database driver supported by [`Database`](crate::Database).
///
/// Implemented for [`sqlx::Postgres`] (feature `postgres`) and
/// [`sqlx::MySql`] (feature `mysql`, which also serves MariaDB). The hidden
/// methods are an implementation detail and may change in any release.
pub trait Driver: sqlx::Database + sealed::Sealed {
    /// The OpenTelemetry `db.system` value, also the default health-check
    /// name and resilience policy label.
    const SYSTEM: &'static str;

    #[doc(hidden)]
    fn options(config: &SqlConfig) -> Result<(PoolOptions<Self>, ConnectOptions<Self>), SqlError>;

    /// Connect options for migrations: the same server and credentials,
    /// without the server-side statement timeout.
    #[doc(hidden)]
    fn migration_options(config: &SqlConfig) -> Result<ConnectOptions<Self>, SqlError>;

    #[doc(hidden)]
    fn ping(pool: &Pool<Self>) -> BoxFuture<'_, Result<(), sqlx::Error>>;

    #[doc(hidden)]
    fn migrate<'a>(
        pool: &'a Pool<Self>,
        migrator: &'a Migrator,
    ) -> BoxFuture<'a, Result<(), sqlx::migrate::MigrateError>>;
}

fn pool_options<D: sqlx::Database>(config: &SqlConfig) -> PoolOptions<D> {
    PoolOptions::<D>::new()
        .max_connections(config.max_connections)
        .min_connections(config.min_connections)
        .acquire_timeout(config.acquire_timeout)
        .idle_timeout(config.idle_timeout)
        .max_lifetime(config.max_lifetime)
}

#[cfg(feature = "postgres")]
mod postgres {
    use super::*;
    use sqlx::{Postgres, postgres::PgConnectOptions};
    use std::str::FromStr;

    impl sealed::Sealed for Postgres {}

    impl Driver for Postgres {
        const SYSTEM: &'static str = "postgresql";

        fn options(config: &SqlConfig) -> Result<(PoolOptions<Self>, PgConnectOptions), SqlError> {
            let mut connect = Self::migration_options(config)?;
            if let Some(timeout) = config.statement_timeout {
                // Sent in the startup packet, so it applies to every statement
                // on the connection without an extra round trip.
                connect =
                    connect.options([("statement_timeout", format!("{}ms", timeout.as_millis()))]);
            }
            Ok((pool_options(config), connect))
        }

        fn migration_options(config: &SqlConfig) -> Result<PgConnectOptions, SqlError> {
            config.validate()?;
            PgConnectOptions::from_str(config.url())
                .map_err(|_| SqlError::invalid("url", "not a valid PostgreSQL connection URL"))
        }

        fn ping(pool: &Pool<Self>) -> BoxFuture<'_, Result<(), sqlx::Error>> {
            Box::pin(async move { sqlx::query("SELECT 1").execute(pool).await.map(drop) })
        }

        fn migrate<'a>(
            pool: &'a Pool<Self>,
            migrator: &'a Migrator,
        ) -> BoxFuture<'a, Result<(), sqlx::migrate::MigrateError>> {
            Box::pin(migrator.run(pool))
        }
    }
}

#[cfg(feature = "mysql")]
mod mysql {
    use super::*;
    use sqlx::{
        AssertSqlSafe, MySql, MySqlConnection, mysql::MySqlConnectOptions,
        pool::PoolConnectionMetadata,
    };
    use std::{str::FromStr, time::Duration};

    impl sealed::Sealed for MySql {}

    /// MySQL calls the server-side deadline `max_execution_time` (ms, SELECT
    /// only); MariaDB calls it `max_statement_time` (seconds). Try MySQL's
    /// first and fall back on "unknown system variable" (1193).
    async fn statement_timeout(
        connection: &mut MySqlConnection,
        timeout: Duration,
    ) -> Result<(), sqlx::Error> {
        let millis = timeout.as_millis();
        let mysql = format!("SET SESSION max_execution_time = {millis}");
        match sqlx::query(AssertSqlSafe(mysql))
            .execute(&mut *connection)
            .await
        {
            Ok(_) => Ok(()),
            Err(sqlx::Error::Database(error))
                if error
                    .try_downcast_ref::<sqlx::mysql::MySqlDatabaseError>()
                    .is_some_and(|error| error.number() == 1193) =>
            {
                let mariadb = format!(
                    "SET SESSION max_statement_time = {}.{:03}",
                    millis / 1000,
                    millis % 1000
                );
                sqlx::query(AssertSqlSafe(mariadb))
                    .execute(&mut *connection)
                    .await
                    .map(drop)
            }
            Err(error) => Err(error),
        }
    }

    impl Driver for MySql {
        const SYSTEM: &'static str = "mysql";

        fn options(
            config: &SqlConfig,
        ) -> Result<(PoolOptions<Self>, MySqlConnectOptions), SqlError> {
            let connect = Self::migration_options(config)?;
            let mut options = pool_options::<MySql>(config);
            if let Some(timeout) = config.statement_timeout {
                options = options.after_connect(
                    move |connection: &mut MySqlConnection, _: PoolConnectionMetadata| {
                        Box::pin(statement_timeout(connection, timeout))
                    },
                );
            }
            Ok((options, connect))
        }

        fn migration_options(config: &SqlConfig) -> Result<MySqlConnectOptions, SqlError> {
            // The statement timeout is set in `after_connect`, which only the
            // main pool runs, so these options carry none.
            config.validate()?;
            MySqlConnectOptions::from_str(config.url())
                .map_err(|_| SqlError::invalid("url", "not a valid MySQL connection URL"))
        }

        fn ping(pool: &Pool<Self>) -> BoxFuture<'_, Result<(), sqlx::Error>> {
            Box::pin(async move { sqlx::query("SELECT 1").execute(pool).await.map(drop) })
        }

        fn migrate<'a>(
            pool: &'a Pool<Self>,
            migrator: &'a Migrator,
        ) -> BoxFuture<'a, Result<(), sqlx::migrate::MigrateError>> {
            Box::pin(migrator.run(pool))
        }
    }
}
