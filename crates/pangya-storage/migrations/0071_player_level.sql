-- Player level (`profiles.rank`) kept beside the experience total.
--
-- The level a total reaches follows the reference servers' 70 steps (SuperSS-Dev
-- `PlayerInfo::ExpByLevel`, `Game Server/TYPE/player_info.h:36-49`; K4T `EXPSystem.EXPList`,
-- `Functions/EXP/EXPCoreSystem.cs:15`), mirrored by `pangya_domain::PLAYER_LEVEL_EXPERIENCE`.
-- The references persist the level with the experience (`CmdUpdateLevelAndExp`); settlement now
-- writes it with every experience change, and this backfills the accounts that already earned
-- some while every level read as zero. Step `n` is the experience level `n - 1` needs to reach
-- level `n`, so a total reaches the number of steps whose running sum it covers.
WITH steps (level, need) AS (
    VALUES
    (1, 30), (2, 40), (3, 50), (4, 60), (5, 70),
    (6, 140), (7, 105), (8, 125), (9, 145), (10, 165),
    (11, 330), (12, 248), (13, 278), (14, 308), (15, 338),
    (16, 675), (17, 506), (18, 546), (19, 586), (20, 626),
    (21, 1253), (22, 1002), (23, 1052), (24, 1102), (25, 1152),
    (26, 2304), (27, 1843), (28, 1903), (29, 1963), (30, 2023),
    (31, 4046), (32, 3237), (33, 3307), (34, 3377), (35, 3447),
    (36, 6894), (37, 5515), (38, 5595), (39, 5675), (40, 5755),
    (41, 11511), (42, 8058), (43, 8148), (44, 8238), (45, 8328),
    (46, 16655), (47, 8328), (48, 8428), (49, 8528), (50, 8628),
    (51, 17255), (52, 9490), (53, 9690), (54, 9890), (55, 10090),
    (56, 20181), (57, 20181), (58, 20481), (59, 20781), (60, 21081),
    (61, 42161), (62, 37945), (63, 68301), (64, 122942), (65, 221296),
    (66, 442592), (67, 663887), (68, 995831), (69, 1493747), (70, 2240620)
),
reached AS (
    SELECT level, SUM(need) OVER (ORDER BY level) AS total FROM steps
)
UPDATE profiles
SET rank = (SELECT COUNT(*) FROM reached WHERE reached.total <= profiles.experience)
WHERE rank IS DISTINCT FROM (
    SELECT COUNT(*) FROM reached WHERE reached.total <= profiles.experience
);

ALTER TABLE profiles
    ADD CONSTRAINT ck_profiles_rank_level CHECK (rank <= 70);
