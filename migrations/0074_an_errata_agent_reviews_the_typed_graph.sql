-- 勘误 agent（0044 决定 7，第六刀）：抽取之后，一个 agent 按文档复审类型化图谱。
-- 结构先报的（主语或宾语在属性声明的类之外、文档里找不到的名字、日期属性没有日期）
-- 先看，其余抽样；每一次撤、改、加记成一笔动作，带着文档的原话当证据；会牵动图外
-- 东西的动作留给人（0027 那道闸门），agent 不动手。
--
-- `errata_runs`：一份文档一次复审的账——看了几条、问了几次、花了多少 token。度量
-- 「精度换来多少、撤错多少、花了多少」按次数算，不按行数。
--
-- `errata_actions`：每一条看过的事实一行（keep 也记：「没看过的」就是没行的，复审不重复），
-- 加的事实一行。`statement_id` + `predicate_id` 是撤销站得住的关键：物化下一轮会把
-- 活着的陈述再算成同一条类型化行，除非它知道这条（陈述, 属性）被勘误撤过。别的文档
-- 说了同一件事照样算——勘误看的是这份文档，撤的是这份文档产生的那条。
--
-- status：applied 落了地；held 闸门留给人；refused agent 的说法没过验证（引文不在
-- 文档里、名字不在库里、属性不存在），记下来不执行；rejected 人否了留给人的那笔。

CREATE TABLE errata_runs (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    document_id BINARY(16) NOT NULL,
    -- 这一次送去看的：结构报出来的几条、抽样的几条
    flagged INT NOT NULL DEFAULT 0,
    sampled INT NOT NULL DEFAULT 0,
    requests INT NOT NULL DEFAULT 0,
    -- 端点报的用量；端点不报就空着，不编数字
    prompt_tokens BIGINT,
    completion_tokens BIGINT,
    started_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    finished_at DATETIME(6),
    CONSTRAINT errata_runs_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT errata_runs_document_id_fkey FOREIGN KEY (document_id) REFERENCES documents (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX errata_runs_document_idx ON errata_runs (document_id, started_at);

CREATE TABLE errata_actions (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    run_id BINARY(16) NOT NULL,
    document_id BINARY(16) NOT NULL,
    -- 看的那条类型化事实；add 没有
    fact_id BINARY(16),
    -- 这份文档里产生它的那条陈述与它的属性：物化按这一对跳过
    statement_id BINARY(16),
    predicate_id BINARY(16),
    -- 为什么送去看：结构报的哪一条；空 = 抽样
    flag VARCHAR(255) CONSTRAINT errata_actions_flag_check CHECK (flag IN ('domain', 'range', 'name_absent', 'no_date')),
    action VARCHAR(255) NOT NULL CONSTRAINT errata_actions_action_check CHECK (action IN ('keep', 'retract', 'revise', 'add')),
    reason TEXT NOT NULL,
    -- 文档的原话：撤、改、加都得引一句；keep 不用
    quote VARCHAR(255),
    -- 动作指向的那条事实（改成什么、加什么；撤的就是看的那条），名字与 id 都在，
    -- 队列卡片读名字，执行读 id
    proposed JSON,
    new_fact_id BINARY(16),
    status VARCHAR(64) NOT NULL CONSTRAINT errata_actions_status_check CHECK (status IN ('applied', 'held', 'refused', 'rejected')),
    -- 闸门的理由（0027 的写法：`derived 2` / `answered 1` / `contradiction CEO of`）或拒绝的理由
    detail TEXT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    decided_at DATETIME(6),
    decided_by BINARY(16),
    CONSTRAINT errata_actions_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_run_id_fkey FOREIGN KEY (run_id) REFERENCES errata_runs (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_document_id_fkey FOREIGN KEY (document_id) REFERENCES documents (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_fact_id_fkey FOREIGN KEY (fact_id) REFERENCES facts (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_statement_id_fkey FOREIGN KEY (statement_id) REFERENCES facts (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_predicate_id_fkey FOREIGN KEY (predicate_id) REFERENCES relation_types (id) ON DELETE CASCADE,
    CONSTRAINT errata_actions_new_fact_id_fkey FOREIGN KEY (new_fact_id) REFERENCES facts (id) ON DELETE SET NULL,
    CONSTRAINT errata_actions_decided_by_fkey FOREIGN KEY (decided_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX errata_actions_kb_status_idx ON errata_actions (kb_id, status, created_at);

CREATE INDEX errata_actions_fact_idx ON errata_actions (fact_id);

CREATE INDEX errata_actions_statement_idx ON errata_actions (status, statement_id, predicate_id, action);
