-- Snippets feed 显式域归属（0077 §5.1：csv / json 的 domain_key 列映射）。
--
-- feed 显式给出的 domain_key 落库，解析成 snippets.domain_id 后即视为显式归属：
-- 自动规则（reconcile_source_snippets / reconcile_kb）不再覆盖显式归属，避免规则
-- 抢走上游指定的域。feed 不再给出 domain_key 时本列清空，条目重新回到规则匹配。

ALTER TABLE snippets ADD COLUMN domain_key VARCHAR(255);