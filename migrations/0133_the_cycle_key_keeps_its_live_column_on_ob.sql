-- 0129 重建 axiom_violations 的字符串列时 DROP 了 live_axiom_violations_cycle_key，
-- OB 把依赖它的 axiom_violations_cycle_key 静默摘掉那一列，环键退化成 (kb_id, path)：
-- 同一知识库里任意两条 path 相同的违规（kind 不是 cycle、或已 resolved 的行也算）都会撞唯一键。
-- 0054 的语义是只有 kind = 'cycle' 的行才占环键位，live 列为 NULL 的行不进键。
DROP INDEX `axiom_violations_cycle_key` ON `axiom_violations`;
CREATE UNIQUE INDEX `axiom_violations_cycle_key` ON `axiom_violations` (`kb_id`, (CAST(`path` AS CHAR(512))), `live_axiom_violations_cycle_key`);