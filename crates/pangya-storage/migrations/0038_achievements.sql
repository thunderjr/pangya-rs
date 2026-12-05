-- Achievements (issue #9).
--
-- An achievement is the same structure as a daily quest on the wire and in SuperSS-Dev's model
-- (`AchievementInfo`, one row per `Achievement.iff` group or `QuestItem.iff` quest, with one
-- progress counter per `QuestStuff.iff` objective), so it shares the quest tables and is told
-- apart by `kind`. Achievements are created once per player, `active` until every objective
-- clears, then `completed`.
ALTER TABLE player_quests
    ADD COLUMN kind TEXT NOT NULL DEFAULT 'daily',
    DROP CONSTRAINT ck_player_quests_status,
    ADD CONSTRAINT ck_player_quests_kind_status CHECK (
        (kind = 'daily' AND (
            (status = 'offered' AND accepted_at IS NULL)
            OR (status = 'accepted' AND accepted_at IS NOT NULL)
        ))
        OR (kind = 'achievement' AND status IN ('active', 'completed'))
    );
CREATE UNIQUE INDEX uq_player_quests_achievement
    ON player_quests (account_id, quest_type_id) WHERE kind = 'achievement';

-- When an objective cleared; the wire's per-objective clear time.
ALTER TABLE player_quest_counters
    ADD COLUMN cleared_at TIMESTAMPTZ;
