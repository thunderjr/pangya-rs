//! PostgreSQL persistence for lifetime match statistics (the `0x0045` block).
//!
//! A match's statistics are added once per `(match, account)`: the `match_statistics_reports`
//! row and the totals change in one transaction, so a replayed `0x0006` or a retried settlement
//! cannot count a match twice. Sums and maxima follow SuperSS-Dev's `UserInfo::add`
//! (`Game Server/TYPE/pangya_game_st.h:614-712`).

use super::*;
use pangya_domain::{MatchId, MatchStatisticsDelta, MatchStatisticsRecorded, PlayerStatistics};

/// A distance the client reported, made safe to store: not a number or negative is zero.
fn distance(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// The totals columns, in [`MatchStatisticsDelta::COUNTERS`] order then the four others.
fn totals_columns() -> String {
    let mut columns = MatchStatisticsDelta::COUNTERS.join(", ");
    columns.push_str(", score, best_drive, best_long_putt, best_chip_in");
    columns
}

fn read_totals(row: &sqlx::postgres::PgRow) -> Result<PlayerStatistics, RepositoryError> {
    let count = MatchStatisticsDelta::COUNTERS.len();
    let mut counters = Vec::with_capacity(count);
    for index in 0..count {
        let value: i64 = row.try_get(index).map_err(repository_db_error)?;
        counters.push(u64::try_from(value).map_err(|_| RepositoryError::CorruptData)?);
    }
    let score: i64 = row.try_get(count).map_err(repository_db_error)?;
    let best_drive: f32 = row.try_get(count + 1).map_err(repository_db_error)?;
    let best_long_putt: f32 = row.try_get(count + 2).map_err(repository_db_error)?;
    let best_chip_in: f32 = row.try_get(count + 3).map_err(repository_db_error)?;
    PlayerStatistics::from_counters(&counters, score, best_drive, best_long_putt, best_chip_in)
        .ok_or(RepositoryError::CorruptData)
}

async fn load_totals(
    connection: &mut PgConnection,
    account_id: AccountId,
) -> Result<PlayerStatistics, RepositoryError> {
    let row = sqlx::query(&format!(
        "SELECT {} FROM player_statistics WHERE account_id = $1",
        totals_columns()
    ))
    .bind(account_id.get())
    .fetch_optional(&mut *connection)
    .await
    .map_err(repository_db_error)?;
    row.as_ref()
        .map_or(Ok(PlayerStatistics::default()), read_totals)
}

impl PgRepository {
    pub(crate) async fn record_match_statistics_inner(
        &self,
        account_id: AccountId,
        match_id: MatchId,
        delta: MatchStatisticsDelta,
    ) -> Result<MatchStatisticsRecorded, RepositoryError> {
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let recorded = sqlx::query(
            "INSERT INTO match_statistics_reports (match_id, account_id) VALUES ($1, $2) \
             ON CONFLICT DO NOTHING",
        )
        .bind(match_id.get())
        .bind(account_id.get())
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?
        .rows_affected();
        if recorded == 0 {
            let totals = load_totals(&mut transaction, account_id).await?;
            transaction.commit().await.map_err(repository_db_error)?;
            return Ok(MatchStatisticsRecorded {
                totals,
                replayed: true,
            });
        }
        let counters = MatchStatisticsDelta::COUNTERS;
        let count = counters.len();
        // Column names come from the compile-time field list, never from input.
        let placeholders: Vec<String> = (2..count + 6).map(|index| format!("${index}")).collect();
        let sums: Vec<String> = counters
            .iter()
            .chain(std::iter::once(&"score"))
            .map(|column| format!("{column} = player_statistics.{column} + EXCLUDED.{column}"))
            .chain(
                ["best_drive", "best_long_putt", "best_chip_in"]
                    .iter()
                    .map(|column| {
                        format!(
                            "{column} = GREATEST(player_statistics.{column}, EXCLUDED.{column})"
                        )
                    }),
            )
            .collect();
        let statement = format!(
            "INSERT INTO player_statistics (account_id, {columns}) VALUES ($1, {values}) \
             ON CONFLICT (account_id) DO UPDATE SET {sums}, updated_at = now() \
             RETURNING {columns}",
            columns = totals_columns(),
            values = placeholders.join(", "),
            sums = sums.join(", "),
        );
        let mut query = sqlx::query(&statement).bind(account_id.get());
        for value in delta.counters() {
            query = query.bind(i64::from(value));
        }
        let row = query
            .bind(i64::from(delta.score))
            .bind(distance(delta.best_drive))
            .bind(distance(delta.best_long_putt))
            .bind(distance(delta.best_chip_in))
            .fetch_one(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        let totals = read_totals(&row)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(MatchStatisticsRecorded {
            totals,
            replayed: false,
        })
    }

    pub(crate) async fn load_player_statistics_inner(
        &self,
        account_id: AccountId,
    ) -> Result<PlayerStatistics, RepositoryError> {
        let mut connection = self.pool.acquire().await.map_err(repository_db_error)?;
        load_totals(&mut connection, account_id).await
    }
}
