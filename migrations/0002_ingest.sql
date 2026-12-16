-- [OB] 向量列：PG 的不定维 vector 在 OB 上必须定维（不定维报 1064）。
-- [OB] 本文件按 OB_VECTOR_DIM=1024 生成；换嵌入模型（维度不同）必须重建这些列。
-- 摄入管道：来源、文档、分块、版本与同步记录。

-- 来源即文件夹：source 是 Library 中的容器，挂着它摄入的文档，可定时同步。
-- kind: upload（手动上传的虚拟归属，通常 source_id 为 NULL）| watch_folder | url | rss | api。
-- 设计见 docs/DESIGN.md §4 摄入渠道
CREATE TABLE sources (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    kind VARCHAR(255) NOT NULL DEFAULT 'upload',
    name VARCHAR(255) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- 各种源自己的配置（url 列表、rss 地址、选择器…）。形状按 kind 变，
    -- 所以是 JSONB 而不是一堆稀疏列
    config JSON NOT NULL,
    -- NULL = 仅手动同步
    sync_interval_minutes INTEGER,
    last_sync_at DATETIME(6),
    last_sync_status VARCHAR(255) NOT NULL DEFAULT 'never'
 CONSTRAINT sources_last_sync_status_check CHECK (last_sync_status IN ('never', 'queued', 'running', 'ok', 'failed')),
    last_sync_error VARCHAR(255),
    last_sync_added INTEGER NOT NULL DEFAULT 0,
    icon VARCHAR(255),
    -- cron 表达式（标准 5 段），与 sync_interval_minutes 互斥。
    -- UI 用可视化选择器构建，Advanced 模式才暴露原生表达式
    sync_cron VARCHAR(255),
    -- **明文存，不是哈希。** 自部署威胁模型下「只看一次」是自找麻烦：
    -- 改存明文随时可查（Editor 权限专用端点）。DB 失守时文档本体早已泄露，
    -- 密钥哈希化没有额外收益；Rotate 保留应对泄露
    ingest_token VARCHAR(255),
    CONSTRAINT sources_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX sources_kb_idx ON sources (kb_id);

CREATE TABLE documents (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    source_id BINARY(16),
    filename VARCHAR(255) NOT NULL,
    mime VARCHAR(255) NOT NULL DEFAULT 'application/octet-stream',
    size_bytes BIGINT NOT NULL DEFAULT 0,
    sha256 VARCHAR(64) NOT NULL,
    -- pending → parsing → indexing → embedding → ready | failed
    status VARCHAR(255) NOT NULL DEFAULT 'pending'
 CONSTRAINT documents_status_check CHECK (status IN ('pending', 'parsing', 'indexing', 'embedding', 'ready', 'failed')),
    error VARCHAR(255),
    -- 文档时间：可信分级 + 可修改（见 DESIGN.md 4.2）
    doc_time DATETIME(6),
    doc_time_source VARCHAR(255) NOT NULL DEFAULT 'file_mtime',
    text_len INT NOT NULL DEFAULT 0,
    chunk_count INT NOT NULL DEFAULT 0,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    -- 图谱抽取状态。**与摄入管道状态分离**：两段式可用，解析完就能检索，
    -- 抽取慢慢跑
    graph_status VARCHAR(255) NOT NULL DEFAULT 'none'
 CONSTRAINT documents_graph_status_check CHECK (graph_status IN ('none', 'queued', 'extracting', 'done', 'failed')),
    -- 文档标签（过滤与批量组织；不做实体文件夹）。
    --
    -- **今天四层皆空，而且是故意留着的。** 没有任何地方写它、读它、露出它——
    -- `set_document_tags` 零调用，前端连字段名都没提过。它穿过了 53 → 19 → 10
    -- 三轮迁移折叠，没有一轮有人想起它。
    --
    -- 留着不是忘了删：**标签会是这张表上唯一「人自己贴的」维度**。来源是文档
    -- 从哪来的，名字与状态是系统给的，三者都不表达「这批要脱敏」「Q3 那一包」
    -- 这种横跨来源的、只有人知道的分组。
    --
    -- 反对的一面同样成立：Utopia 的立论是**图才是组织结构**，而 0009 / 0010 /
    -- 0011 删掉的正是「与本体重复的机制」。加了它就是在图旁边另建一套组织系统。
    -- 还有更锋利的一问：标签背后最常见的真实需求是「这篇我还没核对」，而那不是
    -- 标签，是**审阅状态**——那东西该有一等公民的表示。
    --
    -- 悬而未决，等外部意见。下一个想清理死代码的人：这一段就是结论，别直接删。
    -- OB 的 JSON 列不能有默认值（1101），严格模式下省略此列会 1364：允许 NULL，
    -- 读取模型（Document.tags）用 sqlx(default) 把 NULL 按空数组答
    tags JSON NULL,
    -- 来源内的逻辑身份（watch_folder 相对路径 / url / rss guid / api external_id）。
    -- 摄入据此做三路判定：新增 / 变更 / 未变——内容变了原地替换文档而不是堆积
    -- 新文档，旧版本记入 document_versions
    external_key VARCHAR(512),
    -- 目录里消失的文件打这个戳。**默认保留不删**
    missing_since DATETIME(6),
    -- 抽取失败的原因。独立成列而不是复用 error：那一列归解析管道所有
    -- （set_status 会清空它），互不干扰
    graph_error VARCHAR(255),
    -- 抽取任务的所有权凭证。重抽时自增即「解雇」正在跑的那个任务：它每处理完
    -- 一个分块回读一次，发现 epoch 变了就安静退出，把文档让给新任务。
    -- 单靠 graph_status 判断不可靠——接手者会把状态写回 extracting，旧任务无从分辨
    extract_epoch INT NOT NULL DEFAULT 0,
    CONSTRAINT documents_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT documents_source_id_fkey FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX documents_kb_idx ON documents (kb_id, created_at);

-- [OB] 去掉：CREATE INDEX documents_tags_idx ON documents USING gin (tags)

CREATE UNIQUE INDEX documents_kb_sha_idx ON documents (kb_id, sha256);

CREATE TABLE chunks (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    document_id BINARY(16) NOT NULL,
    seq INT NOT NULL,
    text TEXT NOT NULL,
    heading VARCHAR(255),
    char_start INT NOT NULL DEFAULT 0,
    char_end INT NOT NULL DEFAULT 0,
    -- 维度不定（随所选 embedding 模型），P1 顺扫检索；量大后按已配维度建 HNSW 索引
    embedding VECTOR(1024),
    -- 版本软删除：文档更新时旧分块打标（superseded_at）而非物理删除——
    -- fact_evidence 引用不断链、旧版原文可回放；打标时 embedding 清空（旧版不参与检索）
    doc_version INT NOT NULL DEFAULT 1,
    superseded_at DATETIME(6),
    -- 图谱抽取完成标记：文档更新时被"认领"的未变分块携带它跳过重抽（增量抽取），
    -- 也让中断的抽取可断点续跑
    extracted_at DATETIME(6),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT chunks_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT chunks_document_id_fkey FOREIGN KEY (document_id) REFERENCES documents (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX chunks_document_idx ON chunks (document_id, seq);

CREATE INDEX chunks_kb_idx ON chunks (kb_id);

CREATE INDEX chunks_live_idx ON chunks (document_id, superseded_at);

ALTER TABLE documents ADD COLUMN live_documents_source_key_idx TINYINT AS (IF(external_key IS NOT NULL, 1, NULL)) STORED;

CREATE UNIQUE INDEX documents_source_key_idx ON documents (source_id, external_key, live_documents_source_key_idx);

-- 版本回放的原料（文件 blob 内容寻址，不删）
CREATE TABLE document_versions (
    id BINARY(16) PRIMARY KEY,
    document_id BINARY(16) NOT NULL,
    version INTEGER NOT NULL,
    sha256 VARCHAR(64) NOT NULL,
    size_bytes BIGINT NOT NULL DEFAULT 0,
    ingested_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT document_versions_document_id_version_key UNIQUE (document_id, version),
    CONSTRAINT document_versions_document_id_fkey FOREIGN KEY (document_id) REFERENCES documents (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- 每次同步一行（时间/状态/产出/错误），渠道的可审计历史。
-- 每来源仅保留最近 50 条（finish_run 时修剪）
CREATE TABLE source_sync_runs (
    id BINARY(16) PRIMARY KEY,
    source_id BINARY(16) NOT NULL,
    started_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    finished_at DATETIME(6),
    status VARCHAR(255) NOT NULL DEFAULT 'running' CONSTRAINT source_sync_runs_status_check CHECK (status IN ('running', 'ok', 'failed')),
    created_docs INTEGER NOT NULL DEFAULT 0,
    updated_docs INTEGER NOT NULL DEFAULT 0,
    error VARCHAR(255),
    CONSTRAINT source_sync_runs_source_id_fkey FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX source_sync_runs_source_idx ON source_sync_runs (source_id, started_at);