-- [OB] 去掉：CREATE EXTENSION IF NOT EXISTS vector

CREATE TABLE organizations (
    id BINARY(16) PRIMARY KEY,
    name VARCHAR(255) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE TABLE users (
    id BINARY(16) PRIMARY KEY,
    org_id BINARY(16) NOT NULL,
    -- **唯一性只约束在职账号**，见下面那个部分索引。停用之后地址就放开了——
    -- 否则「停用」等于「这个邮箱永久报废」，同一个人回来都建不了新账号
    email VARCHAR(255) NOT NULL,
    password_hash VARCHAR(255) NOT NULL,
    display_name VARCHAR(255) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- 单租户部署里的系统管理员。第一个注册的人自动是（见 accounts.rs）
    is_admin TINYINT(1) NOT NULL DEFAULT 0,
    -- **软删除，不是 DELETE。** 审计事件、合并日志、改类账本、口径确认的
    -- `actor_id` 都指着这个人，而那些是审计材料——人走了仍然要能回答
    -- 「当时是谁做的」。停用只断访问：`find_user_by_email` 与
    -- `find_user_by_id` 各带一句 `deactivated_at IS NULL`，前者挡登录、
    -- 后者挡已签发的 token（会话校验走它，所以停用立即生效）
    deactivated_at DATETIME(6),
    -- 谁停的。裸外键——停用者自己也可能被停用，而那条记录还得在
    deactivated_by BINARY(16),
    CONSTRAINT users_org_id_fkey FOREIGN KEY (org_id) REFERENCES organizations (id) ON DELETE CASCADE,
    CONSTRAINT users_deactivated_by_fkey FOREIGN KEY (deactivated_by) REFERENCES users (id)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- email 唯一，**但只管在职的**。停用过的账号里可以有重复地址，
-- 所以按 email 找人的查询必须带 `deactivated_at IS NULL`——它本来就要带
-- （不然停用的人还能登录），这里让那一句同时也是正确性的保证。
ALTER TABLE users ADD COLUMN live_users_email_active_idx TINYINT AS (IF(deactivated_at IS NULL, 1, NULL)) STORED;

CREATE UNIQUE INDEX users_email_active_idx ON users (email, live_users_email_active_idx);

CREATE TABLE workspaces (
    id BINARY(16) PRIMARY KEY,
    org_id BINARY(16) NOT NULL,
    name VARCHAR(255) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT workspaces_org_id_fkey FOREIGN KEY (org_id) REFERENCES organizations (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE TABLE memberships (
    user_id BINARY(16) NOT NULL,
    workspace_id BINARY(16) NOT NULL,
    role VARCHAR(255) NOT NULL CONSTRAINT memberships_role_check CHECK (role IN ('owner', 'admin', 'editor', 'viewer')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT memberships_pkey PRIMARY KEY (user_id, workspace_id),
    CONSTRAINT memberships_user_id_fkey FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
    CONSTRAINT memberships_workspace_id_fkey FOREIGN KEY (workspace_id) REFERENCES workspaces (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX memberships_workspace_idx ON memberships (workspace_id);

CREATE TABLE knowledge_bases (
    id BINARY(16) PRIMARY KEY,
    workspace_id BINARY(16) NOT NULL,
    name VARCHAR(255) NOT NULL,
    kind VARCHAR(255) NOT NULL DEFAULT 'knowledge' CONSTRAINT knowledge_bases_kind_check CHECK (kind IN ('knowledge', 'memory')),
    description TEXT,
    -- 部署的公共默认空间（workspace 里第一个建的库）：永远 open、不可删（API 强制）
    is_default TINYINT(1) NOT NULL DEFAULT 0,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- open 库无矩阵记录时按部署角色行事，restricted 库仅 kb_members 里的成员
    -- 可见（外人 NotFound）
    visibility VARCHAR(255) NOT NULL DEFAULT 'open'
 CONSTRAINT knowledge_bases_visibility_check CHECK (visibility IN ('open', 'restricted')),
    -- 要不要替人扩本体。**显式开关而不是从行为里推断**：从前靠「本体有没有被
    -- 碰过」来判断，推错了会很荒唐——在提案上点一次 Add 就永久关掉建议功能，
    -- 因为那记了一条带操作人的本体动作。而且它一旦为假就永不再真，本体被冻结在
    -- 第一批文档碰巧包含的词汇上，可来源是每天持续进文档的
    auto_extend_ontology TINYINT(1) NOT NULL DEFAULT 1,
    -- **不是「系统语言」**（见 docs/decisions/0004）。界面语言在客户端，后端没有
    -- locale。这一列管的是**语料的语言**：类的 description 逐字进抽取提示词，
    -- 读者是正在读你文档的模型——描述与被判断的文本同语言，判断更稳。所以中国
    -- 团队读英文技术文档时，界面要中文而这一列该是 'en'，一个开关按不下去这两件事。
    --
    -- 取值收在 CHECK 里而不是应用层：这一列会被用来挑一张编译期常量表，写进一个
    -- 没有对应表的值只会静默回落到英文，不报错——那种错最难查
    ontology_lang VARCHAR(255) NOT NULL DEFAULT 'en',
    -- 默认库永远 open（规则在 API 强制，这里是 DB 级双保险）
    CONSTRAINT kb_default_open CHECK ((is_default = 0) OR visibility = 'open'),
    CONSTRAINT knowledge_bases_ontology_lang_chk CHECK (ontology_lang IN ('en', 'zh')),
    CONSTRAINT knowledge_bases_workspace_id_fkey FOREIGN KEY (workspace_id) REFERENCES workspaces (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX knowledge_bases_workspace_idx ON knowledge_bases (workspace_id);

-- 任务队列：FOR UPDATE SKIP LOCKED 消费，见 docs/DESIGN.md 第 2 节
CREATE TABLE jobs (
    id BIGINT AUTO_INCREMENT PRIMARY KEY,
    kind VARCHAR(255) NOT NULL,
    payload JSON NOT NULL,
    status VARCHAR(64) NOT NULL DEFAULT 'queued' CONSTRAINT jobs_status_check CHECK (status IN ('queued', 'running', 'done', 'failed')),
    attempts INT NOT NULL DEFAULT 0,
    max_attempts INT NOT NULL DEFAULT 3,
    run_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    locked_at DATETIME(6),
    last_error TEXT,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX jobs_claim_idx ON jobs (status, run_at);

-- 工作区级 LLM 设置（对话与 embedding 分开配置，OpenAI 兼容协议）
CREATE TABLE llm_settings (
    workspace_id BINARY(16) PRIMARY KEY,
    chat_base_url VARCHAR(255),
    chat_api_key VARCHAR(255),
    chat_model VARCHAR(255),
    embed_base_url VARCHAR(255),
    embed_api_key VARCHAR(255),
    embed_model VARCHAR(255),
    embed_dim INT,
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT llm_settings_workspace_id_fkey FOREIGN KEY (workspace_id) REFERENCES workspaces (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- KB 级访问控制。部署角色挂隐形 workspace（memberships 不动）；每个 KB 自带
-- 角色矩阵，在库自己的 Settings 里配置
CREATE TABLE kb_members (
    kb_id BINARY(16) NOT NULL,
    user_id BINARY(16) NOT NULL,
    role VARCHAR(255) NOT NULL CONSTRAINT kb_members_role_check CHECK (role IN ('viewer', 'editor', 'admin')),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- 谁把这个成员加进来的（无人可归时留 NULL，展示退化为只有时间）
    added_by BINARY(16),
    CONSTRAINT kb_members_pkey PRIMARY KEY (kb_id, user_id),
    CONSTRAINT kb_members_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT kb_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
    CONSTRAINT kb_members_added_by_fkey FOREIGN KEY (added_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE TABLE deployment_settings (
    singleton TINYINT(1) PRIMARY KEY DEFAULT 1 CONSTRAINT deployment_settings_singleton_check CHECK ((singleton = 1)),
    open_registration TINYINT(1) NOT NULL DEFAULT 1,
    -- 任务 worker 并发数（系统设置可改；调度循环热读，改动即时生效）。
    -- **这是外层兜底而不是节流**：真正的节流交给按模型的信号量（见
    -- model_concurrency），这里只防任务无限堆积。要明显大于各模型限额之和，
    -- 否则被限流的任务会占满槽位把别的饿死
    worker_concurrency INT NOT NULL DEFAULT 32
 CONSTRAINT deployment_settings_worker_concurrency_check CHECK (worker_concurrency BETWEEN 1 AND 32),
    -- 本体铺进抽取提示词的字符预算，超了就改成按分块检索候选。
    -- 放部署设置而不是环境变量：这一档要能不重启就改——定它需要每个本体规模
    -- 下全量内联与按块检索各一组对照，靠重启服务改一档的话，那条曲线不会有人
    -- 跑第二遍。24000 字符（约 6000 token）是拍的，正等那条曲线来定
    ontology_prompt_budget INTEGER NOT NULL DEFAULT 24000,
    -- 没在 model_concurrency 里配过的模型走这个缺省
    default_model_concurrency INT NOT NULL DEFAULT 10,
    -- JWT 签名密钥。**首次启动自动生成**，于是「照 README 跑起来」和「安全」
    -- 不再是两件要分别做的事——默认值 dev-secret-change-me 上生产这类事故，
    -- 靠提醒是防不住的。UTOPIA_JWT_SECRET 仍然优先于本列：轮换密钥、或者要
    -- 多个实例显式对齐时填环境变量即可，那条路没有被关掉
    jwt_secret VARCHAR(255),
    -- 新库的 ontology_lang 缺省，含义见 knowledge_bases.ontology_lang
    default_ontology_lang VARCHAR(255) NOT NULL DEFAULT 'en',
    CONSTRAINT deployment_default_ontology_lang_chk
        CHECK (default_ontology_lang IN ('en', 'zh'))
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

INSERT INTO deployment_settings VALUES ();

-- 并发限制**按模型算，不按部署算**。真正的约束是模型供应商的速率限制，那是
-- 按模型（连同 base_url）来的：本地 Ollama 可能只扛 2 个并发，托管 API 能吃
-- 50——一个全局数字管两者本来就不对。
--
-- 限流放在 LLM 调用处而不是任务调度处：不调模型的任务（文件夹同步）不该受它
-- 约束，调不同模型的任务（抽取用 chat、摄入用 embedding）之间也不该互相挤。
CREATE TABLE model_concurrency (
    base_url VARCHAR(512) NOT NULL,
    model VARCHAR(128) NOT NULL,
    max_concurrent INT NOT NULL CONSTRAINT model_concurrency_max_concurrent_check CHECK (max_concurrent BETWEEN 1 AND 256),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT model_concurrency_pkey PRIMARY KEY (base_url, model)
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;
