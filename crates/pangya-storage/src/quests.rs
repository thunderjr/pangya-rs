//! PostgreSQL persistence for daily quests (issue #8) and achievements (issue #9).
//!
//! The lifecycle follows SuperSS-Dev's `MgrDailyQuest` (`Game Server/UTIL/mgr_daily_quest.cpp`):
//! one shared lineup per day, offered quests replaced when the day changes, counters created on
//! accept, quests removed on dismiss and on reward. Every operation is one transaction under the
//! account lock, so concurrent requests from one player serialize.
//!
//! Achievements share the tables with `kind = 'achievement'`, as SuperSS-Dev keeps daily quests
//! and achievements in one `MgrAchievement` map (`Game Server/UTIL/mgr_achievement.cpp`). The
//! daily quest operations touch `kind = 'daily'` rows only.

use super::*;
use pangya_domain::{
    DailyQuestRefresh, ItemStacking, MAX_QUEST_REQUEST_IDS, PlayerQuest, QuestCounter,
    QuestCounterProgress, QuestKind, QuestObjective, QuestRewardGrant, QuestSubmitOutcome,
};

const DAILY: &str = "daily";
const ACHIEVEMENT: &str = "achievement";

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

type CounterRow = (i64, i64, i64, i64, i64, i64, Option<DateTime<Utc>>);

/// Loads quests with their counters. `kind` restricts the load to daily quests or achievements,
/// `only` to the named ids.
async fn load_quests(
    connection: &mut PgConnection,
    account_id: AccountId,
    kind: Option<&str>,
    only: Option<&[i64]>,
) -> Result<Vec<PlayerQuest>, RepositoryError> {
    let rows: Vec<(i64, i64, String, String)> = sqlx::query_as(
        "SELECT id, quest_type_id, kind, status FROM player_quests \
         WHERE account_id = $1 AND ($2::TEXT IS NULL OR kind = $2) \
           AND ($3::BIGINT[] IS NULL OR id = ANY($3)) ORDER BY id",
    )
    .bind(account_id.get())
    .bind(kind)
    .bind(only.map(<[i64]>::to_vec))
    .fetch_all(&mut *connection)
    .await
    .map_err(repository_db_error)?;
    let counters: Vec<CounterRow> = sqlx::query_as(
        "SELECT c.id, c.quest_id, c.objective_type_id, c.counter_type_id, c.value, c.target, \
                c.cleared_at \
         FROM player_quest_counters c \
         JOIN player_quests q ON q.account_id = c.account_id AND q.id = c.quest_id \
         WHERE c.account_id = $1 AND ($2::TEXT IS NULL OR q.kind = $2) \
           AND ($3::BIGINT[] IS NULL OR c.quest_id = ANY($3)) ORDER BY c.id",
    )
    .bind(account_id.get())
    .bind(kind)
    .bind(only.map(<[i64]>::to_vec))
    .fetch_all(&mut *connection)
    .await
    .map_err(repository_db_error)?;
    let mut by_quest: BTreeMap<i64, Vec<QuestCounter>> = BTreeMap::new();
    for (counter_id, quest_id, objective, counter_type, value, target, cleared_at) in counters {
        by_quest.entry(quest_id).or_default().push(QuestCounter {
            id: counter_id,
            objective_type_id: to_u32(objective)?,
            counter_type_id: to_u32(counter_type)?,
            value: to_u32(value)?,
            target: to_u32(target)?,
            cleared_at: cleared_at.map(Into::into),
        });
    }
    rows.into_iter()
        .map(|(id, quest_type_id, kind, status)| {
            let (kind, accepted) = match (kind.as_str(), status.as_str()) {
                (DAILY, "offered") => (QuestKind::Daily, false),
                (DAILY, "accepted") => (QuestKind::Daily, true),
                (ACHIEVEMENT, "active" | "completed") => (QuestKind::Achievement, true),
                _ => return Err(RepositoryError::CorruptData),
            };
            Ok(PlayerQuest {
                id,
                kind,
                quest_type_id: to_u32(quest_type_id)?,
                accepted,
                counters: by_quest.remove(&id).unwrap_or_default(),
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
                    "DELETE FROM player_quests \
                     WHERE account_id = $1 AND kind = 'daily' AND status = 'offered' \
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
        let quests = load_quests(&mut transaction, account_id, Some(DAILY), None).await?;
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
                 WHERE account_id = $1 AND id = $2 AND kind = 'daily' FOR UPDATE",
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
        let quests =
            load_quests(&mut transaction, account_id, Some(DAILY), Some(&accepted)).await?;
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
        let quests = load_quests(&mut transaction, account_id, Some(DAILY), Some(&ids)).await?;
        sqlx::query(
            "DELETE FROM player_quests WHERE account_id = $1 AND kind = 'daily' AND id = ANY($2)",
        )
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
        let quests = load_quests(&mut transaction, account_id, Some(DAILY), Some(&ids)).await?;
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
        sqlx::query(
            "DELETE FROM player_quests WHERE account_id = $1 AND kind = 'daily' AND id = ANY($2)",
        )
        .bind(account_id.get())
        .bind(&ids)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)?;
        Ok(QuestSubmitOutcome::Rewarded { quests, granted })
    }

    pub(crate) async fn ensure_achievements_inner(
        &self,
        account_id: AccountId,
        achievements: Vec<(u32, Vec<QuestObjective>)>,
    ) -> Result<(), RepositoryError> {
        if achievements.is_empty() {
            return Ok(());
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        // SuperSS-Dev creates every achievement once, when the player has none
        // (`mgr_achievement.cpp:94-123`); catalog rows added later are not back-filled.
        let existing: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM player_quests \
             WHERE account_id = $1 AND kind = 'achievement')",
        )
        .bind(account_id.get())
        .fetch_one(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if existing {
            return Ok(());
        }
        let type_ids: Vec<i64> = achievements
            .iter()
            .map(|(type_id, _)| i64::from(*type_id))
            .collect();
        let ids: Vec<i64> = sqlx::query_scalar(
            "INSERT INTO player_quests (account_id, quest_type_id, server_day, status, kind) \
             SELECT $1, type_id, 0, 'active', 'achievement' \
             FROM UNNEST($2::BIGINT[]) WITH ORDINALITY AS t(type_id, position) \
             ORDER BY position RETURNING id",
        )
        .bind(account_id.get())
        .bind(&type_ids)
        .fetch_all(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        if ids.len() != achievements.len() {
            return Err(RepositoryError::CorruptData);
        }
        let mut quest_ids = Vec::new();
        let mut objective_ids = Vec::new();
        let mut counter_ids = Vec::new();
        let mut targets = Vec::new();
        // The sequence hands out ids in the SELECT's order, so sorted ids follow the catalog's.
        let mut sorted = ids;
        sorted.sort_unstable();
        for (quest_id, (_, objectives)) in sorted.iter().zip(&achievements) {
            for objective in objectives {
                if objective.target == 0 {
                    return Err(RepositoryError::CorruptData);
                }
                quest_ids.push(*quest_id);
                objective_ids.push(i64::from(objective.objective_type_id));
                counter_ids.push(i64::from(objective.counter_type_id));
                targets.push(i64::from(objective.target));
            }
        }
        sqlx::query(
            "INSERT INTO player_quest_counters \
             (account_id, quest_id, objective_type_id, counter_type_id, target) \
             SELECT $1, quest_id, objective_type_id, counter_type_id, target \
             FROM UNNEST($2::BIGINT[], $3::BIGINT[], $4::BIGINT[], $5::BIGINT[]) \
                  WITH ORDINALITY AS t(quest_id, objective_type_id, counter_type_id, target, position) \
             ORDER BY position",
        )
        .bind(account_id.get())
        .bind(&quest_ids)
        .bind(&objective_ids)
        .bind(&counter_ids)
        .bind(&targets)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)
    }

    pub(crate) async fn load_quest_progress_inner(
        &self,
        account_id: AccountId,
    ) -> Result<Vec<PlayerQuest>, RepositoryError> {
        let mut connection = self.pool.acquire().await.map_err(repository_db_error)?;
        load_quests(&mut connection, account_id, None, None).await
    }

    pub(crate) async fn apply_quest_progress_inner(
        &self,
        account_id: AccountId,
        progress: Vec<QuestCounterProgress>,
    ) -> Result<(), RepositoryError> {
        if progress.is_empty() {
            return Ok(());
        }
        let mut transaction = self.pool.begin().await.map_err(repository_db_error)?;
        lock_active_account(&mut transaction, account_id).await?;
        let mut touched = Vec::new();
        for update in &progress {
            // A counter that already moved (a second connection, a dismissed quest) keeps its
            // value: the update applies only from the value it was computed against.
            let quest_id: Option<i64> = sqlx::query_scalar(
                "UPDATE player_quest_counters \
                 SET value = $4, \
                     cleared_at = CASE WHEN $5 THEN COALESCE(cleared_at, now()) ELSE cleared_at END \
                 WHERE account_id = $1 AND id = $2 AND value = $3 AND cleared_at IS NULL \
                 RETURNING quest_id",
            )
            .bind(account_id.get())
            .bind(update.counter_id)
            .bind(i64::from(update.before))
            .bind(i64::from(update.after))
            .bind(update.cleared)
            .fetch_optional(&mut *transaction)
            .await
            .map_err(repository_db_error)?;
            if let Some(quest_id) = quest_id {
                touched.push(quest_id);
            }
        }
        touched.sort_unstable();
        touched.dedup();
        // An achievement is concluded once every objective cleared (`sys_achievement.cpp:851-860`).
        sqlx::query(
            "UPDATE player_quests q SET status = 'completed' \
             WHERE q.account_id = $1 AND q.id = ANY($2) AND q.kind = 'achievement' \
               AND q.status = 'active' \
               AND NOT EXISTS (SELECT 1 FROM player_quest_counters c \
                               WHERE c.account_id = q.account_id AND c.quest_id = q.id \
                                 AND c.cleared_at IS NULL)",
        )
        .bind(account_id.get())
        .bind(&touched)
        .execute(&mut *transaction)
        .await
        .map_err(repository_db_error)?;
        transaction.commit().await.map_err(repository_db_error)
    }
}
