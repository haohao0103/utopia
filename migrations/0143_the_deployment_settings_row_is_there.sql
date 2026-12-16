-- deployment_settings 是单例表：0001 建表时插了那一行，此后每一个设置项都是 UPDATE
-- 这一行（open_registration、worker_concurrency、ontology_prompt_budget、
-- default_model_concurrency、default_ontology_lang、jwt_secret）。
--
-- 这一行一旦不在了（库是从别处导来的、或某次迁移被半途打断），所有 setter 都是
-- 「UPDATE 0 行、静默成功」，读的人拿到的永远是 Rust 侧的兜底值：设置页改了等于
-- 没改，连报错都没有；ensure_jwt_secret 更是直接报「没有单例行，密钥无处落库」。
--
-- 这里幂等地补回来：表空才插，已有那一行绝不碰（谁手工调过的值原样留着）。
INSERT INTO deployment_settings (singleton)
SELECT 1 FROM DUAL WHERE NOT EXISTS (SELECT 1 FROM deployment_settings);