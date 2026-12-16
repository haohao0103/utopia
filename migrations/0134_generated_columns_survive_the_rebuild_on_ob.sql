-- 0129 重建字符串列时，OB 把**依赖被 DROP 列的生成列**连同索引一并删掉（生成列不能
-- 引用不存在的列，OB 直接连带删除，不报错）。两处退化：
--
--   * agent_decisions：`DROP COLUMN status` 带走了 live_agent_decisions_open_idx 与
--     唯一索引 agent_decisions_open_idx（0035：一个目标同时只有一条开着的建议）。
--     约束消失后同一 target 能插进多条 proposed——库里已经有这样的重复行。
--   * resolution_reviews：DROP COLUMN live_resolution_reviews_pair_idx 让
--     resolution_reviews_pair_idx 被摘掉第 4 列，退化成「同一对实体永远只能有一条评审」
--     ——已 resolved 的行也占唯一位（0005：只有 pending 的行参与配对唯一）。
--
-- 恢复唯一索引前先清掉约束缺失期间攒下的重复行，否则建索引直接撞 1062。
-- 留最早那条（created_at，再按 id 决胜）：同一目标的两条建议里，先提的那条是
-- 裁决器已经看过并写进台账的那条。
DELETE a FROM `agent_decisions` a
    JOIN `agent_decisions` b
      ON a.`target_kind` = b.`target_kind`
     AND a.`target_id` = b.`target_id`
     AND b.`status` = 'proposed'
     AND a.`status` = 'proposed'
     AND (a.`created_at` > b.`created_at`
          OR (a.`created_at` = b.`created_at` AND a.`id` > b.`id`));

ALTER TABLE `agent_decisions`
    ADD COLUMN `live_agent_decisions_open_idx` tinyint(4)
        AS ((case when (`status` = 'proposed') then 1 else NULL end)) STORED;
CREATE UNIQUE INDEX `agent_decisions_open_idx`
    ON `agent_decisions` (`target_kind`, `target_id`, `live_agent_decisions_open_idx`);

DROP INDEX `resolution_reviews_pair_idx` ON `resolution_reviews`;
CREATE UNIQUE INDEX `resolution_reviews_pair_idx`
    ON `resolution_reviews` (`kb_id`, (least(`left_id`, `right_id`)), (greatest(`left_id`, `right_id`)), `live_resolution_reviews_pair_idx`);