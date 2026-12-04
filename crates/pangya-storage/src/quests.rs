//! PostgreSQL persistence for daily quests (issue #8).
//!
//! The lifecycle follows SuperSS-Dev's `MgrDailyQuest` (`Game Server/UTIL/mgr_daily_quest.cpp`):
//! one shared lineup per day, offered quests replaced when the day changes, counters created on
//! accept, quests removed on dismiss and on reward. Every operation is one transaction under the
//! account lock, so concurrent requests from one player serialize.

use super::*;
use pangya_domain::{
    DailyQuestRefresh, ItemStacking, MAX_QUEST_REQUEST_IDS, PlayerQuest, QuestCounter,
    QuestObjective, QuestRewardGrant, QuestSubmitOutcome,
};

fn to_u32(value: i64) -> Result<u32, RepositoryError> {
    u32::try_from(value).map_err(|_| RepositoryError::CorruptData)
}

fn request_ids(quest_ids: Vec<i64>) -> Result<Vec<i64>, RepositoryError> {
    if quest_ids.len() > MAX_QUEST_REQUEST_IDS {
        return Err(RepositoryError::CorruptData);
    }
    let mut ids = quest_ids;
    ids.sort_unstable();
    ids.dedup();
    Ok(ids)
}

/// Loads quests with their counters; `only` restricts the load to the named ids.
async fn load_quests(
    connection: &mut PgConnection,
    account_id: AccountId,
    only: Option<&[i64]>,
) -> Result<Vec<PlayerQuest>, RepositoryError> {
    let rows: Vec<(i64, i64, String)> = sqlx::query_as(
        "SELECT id, quest_type_id, status FROM player_quests \
         WHERE account_id = $1 AND ($2::BIGINT[] IS NULL OR id = ANY($2)) ORDER BY id",
    )
    .bind(account_id.get())
    .bind(only.map(<[i64]>::to_vec))
    .fetch_all(&mut *connection)
    .await
    .map_err(repository_db_error)?;
    let counters: Vec<(i64, i64, i64, i64, i64, i64)> = sqlx::query_as(
        "SELECT id, quest_id, objective_type_id, counter_type_id, value, target \
         FROM player_quest_counters \
         WHERE account_id = $1 AND ($2::BIGINT[] IS NULL OR quest_id = ANY($2)) ORDER BY id",
    )
    .bind(account_id.get())
    .bind(only.map(<[i64]>::to_vec))
    .fetch_all(&mut *connection)
    .await
    .map_err(repository_db_error)?;
    rows.into_iter()
        .map(|(id, quest_type_id, status)| {
            let accepted = match status.as_str() {
                "offered" => false,
                "accepted" => true,
                _ => return Err(RepositoryError::CorruptData),
            };
            let counters = counters
                .iter()
                .filter(|counter| counter.1 == id)
                .map(|&(counter_id, _, objective, counter_type, value, target)| {
                    Ok(QuestCounter {
                        id: counter_id,
                        objective_type_id: to_u32(objective)?,
                        counter_type_id: to_u32(counter_type)?,
                        value: to_u32(value)?,
                        target: to_u32(target)?,
                    })
                })
                .collect::<Result<Vec<_>, RepositoryError>>()?;
            Ok(PlayerQuest {
                id,
                quest_type_id: to_u32(quest_type_id)?,
                accepted,
                counters,
            })
        })
        .collect()
}

impl PgRepository {
    pub(crate) async fn refresh_daily_quests_inner(
        &self,
        account_id: AccountId,
        server_day: i64,
        candidate: Vec<u32>,
    ) -> Result<DailyQuestRefresh, RepositoryError> {
        if server_day < 0 || candidate.len() > 3 {
            return Err(RepositoryError::CorruptData);
        }
        let candidate: Vec<i64> = candidate.into_iter().map(i64::from).collect();
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        // The first writer of the day wins; everyone, including that writer, reads the stored
        // row back, so two servers can never hand out different lineups for one day.
        sqlx::query(
            "INSERT INTO daily_quest_lineups (server_day, quest_type_ids) VALUES ($1, $2) \
             ON CONFLICT (server_day) DO NOTHING",
        )
        .bind(server_day)
        .bind(&candidate)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let lineup: Vec<i64> = sqlx::query_scalar(
            "SELECT quest_type_ids FROM daily_quest_lineups WHERE server_day = $1",
        )
        .bind(server_day)
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let state: Option<(i64, DateTime<Utc>, Option<DateTime<Utc>>)> = sqlx::query_as(
            "SELECT server_day, refreshed_at, accepted_at FROM player_daily_quest_state \
             WHERE account_id = $1 FOR UPDATE",
        )
        .bind(account_id.get())
        .fetch_optional(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        let mut added = Vec::new();
        let mut removed = Vec::new();
        let (refreshed_at, accepted_at) = match state {
            Some((day, refreshed_at, accepted_at)) if day >= server_day => {
                (refreshed_at, accepted_at)
            }
            previous => {
                // SuperSS-Dev drops only the quests still pending acceptance
                // (`mgr_daily_quest.cpp:444-451`); accepted ones carry over.
                removed = sqlx::query_scalar(
                    "DELETE FROM player_quests WHERE account_id = $1 AND status = 'offered' \
                     RETURNING id",
                )
                .bind(account_id.get())
                .fetch_all(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                removed.sort_unstable();
                for quest_type_id in &lineup {
                    let id: i64 = sqlx::query_scalar(
                        "INSERT INTO player_quests (account_id, quest_type_id, server_day, status) \
                         VALUES ($1, $2, $3, 'offered') RETURNING id",
                    )
                    .bind(account_id.get())
                    .bind(quest_type_id)
                    .bind(server_day)
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    added.push(id);
                }
                let refreshed_at: DateTime<Utc> = sqlx::query_scalar(
                    "INSERT INTO player_daily_quest_state (account_id, server_day, refreshed_at) \
                     VALUES ($1, $2, now()) \
                     ON CONFLICT (account_id) DO UPDATE \
                     SET server_day = EXCLUDED.server_day, refreshed_at = EXCLUDED.refreshed_at \
                     RETURNING refreshed_at",
                )
                .bind(account_id.get())
                .bind(server_day)
                .fetch_one(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                (refreshed_at, previous.and_then(|state| state.2))
            }
        };
        let quests = load_quests(&mut transaction, account_id, None).await?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(DailyQuestRefresh {
            lineup: lineup
                .into_iter()
                .map(to_u32)
                .collect::<Result<Vec<_>, _>>()?,
            refreshed_at: refreshed_at.into(),
            accepted_at: accepted_at.map(Into::into),
            quests,
            added,
            removed,
        })
    }

    pub(crate) async fn accept_daily_quests_inner(
        &self,
        account_id: AccountId,
        quest_ids: Vec<i64>,
        objectives: BTreeMap<u32, Vec<QuestObjective>>,
    ) -> Result<Vec<PlayerQuest>, RepositoryError> {
        let ids = request_ids(quest_ids)?;
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let mut accepted = Vec::new();
        for id in ids {
            let row: Option<(i64, String)> = sqlx::query_as(
                "SELECT quest_type_id, status FROM player_quests \
                 WHERE account_id = $1 AND id = $2 FOR UPDATE",
            )
            .bind(account_id.get())
            .bind(id)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            // Only an offered quest is accepted; a repeat or a stranger's id changes nothing,
            // as SuperSS-Dev skips ids it cannot find (`mgr_daily_quest.cpp:584`).
            let Some((quest_type_id, status)) = row else {
                continue;
            };
            if status != "offered" {
                continue;
            }
            let Some(list) = objectives.get(&to_u32(quest_type_id)?) else {
                continue;
            };
            if list.is_empty() {
                continue;
            }
            for objective in list {
                if objective.target == 0 {
                    return Err(RepositoryError::CorruptData);
                }
                sqlx::query(
                    "INSERT INTO player_quest_counters \
                     (account_id, quest_id, objective_type_id, counter_type_id, target) \
                     VALUES ($1, $2, $3, $4, $5)",
                )
                .bind(account_id.get())
                .bind(id)
                .bind(i64::from(objective.objective_type_id))
                .bind(i64::from(objective.counter_type_id))
                .bind(i64::from(objective.target))
                .execute(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
            }
            sqlx::query(
                "UPDATE player_quests SET status = 'accepted', accepted_at = now() \
                 WHERE account_id = $1 AND id = $2",
            )
            .bind(account_id.get())
            .bind(id)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            accepted.push(id);
        }
        if !accepted.is_empty() {
            sqlx::query(
                "UPDATE player_daily_quest_state SET accepted_at = now() WHERE account_id = $1",
            )
            .bind(account_id.get())
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        }
        let quests = load_quests(&mut transaction, account_id, Some(&accepted)).await?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(quests)
    }

    pub(crate) async fn dismiss_daily_quests_inner(
        &self,
        account_id: AccountId,
        quest_ids: Vec<i64>,
    ) -> Result<Vec<PlayerQuest>, RepositoryError> {
        let ids = request_ids(quest_ids)?;
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let quests = load_quests(&mut transaction, account_id, Some(&ids)).await?;
        sqlx::query("DELETE FROM player_quests WHERE account_id = $1 AND id = ANY($2)")
            .bind(account_id.get())
            .bind(&ids)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(quests)
    }

    pub(crate) async fn submit_daily_quests_inner(
        &self,
        account_id: AccountId,
        quest_ids: Vec<i64>,
        rewards: BTreeMap<u32, Vec<QuestRewardGrant>>,
    ) -> Result<QuestSubmitOutcome, RepositoryError> {
        let ids = request_ids(quest_ids)?;
        if ids.is_empty() {
            return Ok(QuestSubmitOutcome::Incomplete);
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let quests = load_quests(&mut transaction, account_id, Some(&ids)).await?;
        // Unlike SuperSS-Dev, which pays any quest the client names (`mgr_daily_quest.cpp:293`),
        // a reward is paid only for an accepted quest whose every counter reached its target.
        if quests.len() != ids.len() || !quests.iter().all(PlayerQuest::is_complete) {
            return Ok(QuestSubmitOutcome::Incomplete);
        }
        let mut granted = Vec::new();
        for quest in &quests {
            let Some(list) = rewards.get(&quest.quest_type_id) else {
                return Ok(QuestSubmitOutcome::RewardRefused);
            };
            for (index, grant) in list.iter().enumerate() {
                let ItemStacking::Stackable { max_stack } = grant.definition.stacking else {
                    return Ok(QuestSubmitOutcome::RewardRefused);
                };
                if grant.definition.kind != ItemKind::Consumable || grant.quantity == 0 {
                    return Ok(QuestSubmitOutcome::RewardRefused);
                }
                let type_id = i64::from(grant.definition.type_id.get());
                let existing: Option<(i64, i64)> = sqlx::query_as(
                    "SELECT id, quantity FROM inventory_items \
                     WHERE account_id = $1 AND item_type_id = $2 \
                       AND inventory_class = 'consumable' ORDER BY id LIMIT 1 FOR UPDATE",
                )
                .bind(account_id.get())
                .bind(type_id)
                .fetch_optional(&mut *transaction)
                .await
                .map_err(repository_db_error)?;
                let before = existing.map_or(0, |row| row.1);
                let after = before + i64::from(grant.quantity);
                if after > i64::from(max_stack) {
                    return Ok(QuestSubmitOutcome::RewardRefused);
                }
                let inventory_id = if let Some((id, _)) = existing {
                    sqlx::query(
                        "UPDATE inventory_items SET quantity = $3, updated_at = now() \
                         WHERE account_id = $1 AND id = $2",
                    )
                    .bind(account_id.get())
                    .bind(id)
                    .bind(after)
                    .execute(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?;
                    id
                } else {
                    sqlx::query_scalar(
                        "INSERT INTO inventory_items \
                         (account_id, item_type_id, starter_key, quantity, inventory_class) \
                         VALUES ($1, $2, $3, $4, 'consumable') RETURNING id",
                    )
                    .bind(account_id.get())
                    .bind(type_id)
                    .bind(format!("quest.{}.{index}", quest.id))
                    .bind(after)
                    .fetch_one(&mut *transaction)
                    .await
                    .map_err(repository_db_error)?
                };
                granted.push((
                    inventory_id,
                    grant.definition.type_id.get(),
                    to_u32(before)?,
                    to_u32(after)?,
                ));
            }
        }
        sqlx::query("DELETE FROM player_quests WHERE account_id = $1 AND id = ANY($2)")
            .bind(account_id.get())
            .bind(&ids)
            .execute(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(QuestSubmitOutcome::Rewarded { quests, granted })
    }
}
