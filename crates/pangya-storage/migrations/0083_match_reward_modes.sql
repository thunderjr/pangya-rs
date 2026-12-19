-- Team Match rewards (`retail-v1`): a winning or drawn team's seat and a losing team's seat,
-- which keeps 0.6 of the experience (SuperSS `GAME/match.cpp:1128-1166`).
ALTER TABLE match_player_rewards
    DROP CONSTRAINT ck_match_player_rewards_mode,
    ADD CONSTRAINT ck_match_player_rewards_mode CHECK (reward_mode IN (
        'versus', 'practice', 'hole_repeat', 'tourney', 'grand_prix', 'grand_prix_rookie',
        'match', 'match_lost'
    ));
