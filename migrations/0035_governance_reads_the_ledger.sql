-- 0025：治理自己跑，先读台账再裁。
--
-- 每库一个开关 governance（缺省关）。开着：抽取结束、有人裁决之后、打开开关那一刻、
-- 每小时一次，排一个 govern 任务，把等人的重复对按先进先出过一遍；两簇之间看一眼
-- 开关，关掉就停在那里。缺省关：合并是改图的动作，agent 的命中还没在哪个库上量过，
-- 与 auto_type_resolution 缺省开的理由正相反（那一档量过 39/41，且只往子树走一格）。
--
-- agent 的每一笔是 agent_decisions 的一行：建议（proposed，等人接受或改判）、自己
-- 裁了（applied，可撤）、人的回答（accepted / overridden / reverted）、被后来的人裁决
-- 盖过（superseded：同名或同实体的另一对由人定了，这条建议过时，那一对回到队列）。
-- 这张表就是审核台的 Agent 队列，也是接受率 / 改判率 / 撤回数的来源。
ALTER TABLE knowledge_bases ADD COLUMN governance TINYINT(1) NOT NULL DEFAULT 0;

CREATE TABLE agent_decisions (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    -- 哪一轮 govern 任务：同一轮里的行是一起看的
    run_id BINARY(16) NOT NULL,
    -- 现在只有 review（重复对）；冲突与事实队列接进来时扩这个 CHECK
    target_kind VARCHAR(64) NOT NULL CONSTRAINT agent_decisions_target_kind_check CHECK (target_kind IN ('review')),
    target_id BINARY(16) NOT NULL,
    -- unsure 也留一行：看过了、说不准，人知道它问过
    action VARCHAR(255) NOT NULL CONSTRAINT agent_decisions_action_check CHECK (action IN ('merge', 'keep', 'unsure')),
    confidence FLOAT NOT NULL DEFAULT 0,
    -- 模型给的一句理由，原话
    reason TEXT,
    -- 它引用的先例：[{event_id, action, left, right, at}]
    precedents JSON NOT NULL,
    status VARCHAR(255) NOT NULL CONSTRAINT agent_decisions_status_check CHECK (status IN
 ('proposed', 'applied', 'accepted', 'overridden', 'reverted', 'superseded')),
    -- applied 且是合并时：entity_merges 的那一行，撤回走它
    merge_id BINARY(16),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    decided_at DATETIME(6),
    decided_by BINARY(16),
    CONSTRAINT agent_decisions_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT agent_decisions_merge_id_fkey FOREIGN KEY (merge_id) REFERENCES entity_merges (id) ON DELETE SET NULL,
    CONSTRAINT agent_decisions_decided_by_fkey FOREIGN KEY (decided_by) REFERENCES users (id)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX agent_decisions_kb_idx ON agent_decisions (kb_id, created_at);

-- 一个目标同时只有一条开着的建议
ALTER TABLE agent_decisions ADD COLUMN live_agent_decisions_open_idx TINYINT AS (IF(status = 'proposed', 1, NULL)) STORED;

CREATE UNIQUE INDEX agent_decisions_open_idx ON agent_decisions (target_kind, target_id, live_agent_decisions_open_idx);
