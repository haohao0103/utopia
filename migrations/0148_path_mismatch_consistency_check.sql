-- 画像人群纠错闭环：规则引擎新增「路径一致性」条件，判断从主语实体出发的
-- 两条一跳关系路径是否指向不同的终点实体。条件配置复用 `operand` 的 JSON
-- 形状，不新增列、不新增表；这里只把 `op` 的取值集合从 8 种放宽到 9 种。
--
-- OB 不支持直接 ALTER 被 CHECK 约束引用的列（0129 / 0147），但本次不改列，
-- 只摘掉旧 CHECK 再装回新 CHECK，与 0147 的写法一致。旧行的 op 都在旧集合里，
-- 新集合是其超集，存量数据无需迁移。

ALTER TABLE `attribute_rule_conditions` DROP CONSTRAINT `attribute_rule_conditions_op_check`;

ALTER TABLE `attribute_rule_conditions` ADD CONSTRAINT `attribute_rule_conditions_op_check`
    CHECK (`op` in ('gt','gte','lt','lte','between','in','not_in','present','path_mismatch'));