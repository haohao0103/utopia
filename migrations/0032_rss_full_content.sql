-- Full-content RSS activation and hydration ledger.
-- Documents remain the authority for accepted content; these tables retain discovery,
-- baseline, retry, and terminal state after an entry leaves the feed window.

-- Deletion events own the identity released by purge. This is historical input,
-- not a second document lifecycle; restore deliberately retains it.
ALTER TABLE document_deletions ADD COLUMN external_key VARCHAR(512);

-- [OB-TODO] UPDATE document_deletions dd SET external_key = d.external_key
-- [OB-TODO]   FROM documents d WHERE d.id = dd.document_id

CREATE INDEX document_deletions_external_key_idx ON document_deletions (external_key, document_id);

ALTER TABLE sources ADD COLUMN rss_generation INTEGER NOT NULL DEFAULT 0;

ALTER TABLE sources ADD COLUMN rss_baselined_at DATETIME(6);

ALTER TABLE sources ADD CONSTRAINT sources_rss_generation_check CHECK (rss_generation >= 0);

CREATE TABLE rss_full_content_entries (
    id BINARY(16) PRIMARY KEY,
    source_id BINARY(16) NOT NULL,
    activation_generation INTEGER NOT NULL CONSTRAINT rss_full_content_entries_activation_generation_check CHECK (activation_generation >= 1),
    external_key VARCHAR(512) NOT NULL,
    title TEXT NOT NULL,
    article_url VARCHAR(255),
    summary TEXT NOT NULL,
    embedded_html VARCHAR(255),
    doc_time DATETIME(6),
    entry_kind VARCHAR(255) NOT NULL CONSTRAINT rss_full_content_entries_entry_kind_check CHECK (entry_kind IN ('baseline','candidate','no_source')),
    current_job_id BIGINT,
    observed_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    first_seen_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    updated_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT rss_full_content_entries_source_id_activation_generation_extern UNIQUE (source_id, activation_generation, external_key),
    CONSTRAINT rss_full_content_entries_check CHECK (octet_length(external_key) <= 4096),
    CONSTRAINT rss_full_content_entries_check1 CHECK (length(title) > 0 AND octet_length(title) <= 2048),
    CONSTRAINT rss_full_content_entries_check2 CHECK (article_url IS NULL OR octet_length(article_url) <= 8192),
    CONSTRAINT rss_full_content_entries_check3 CHECK (octet_length(summary) <= 16384),
    CONSTRAINT rss_full_content_entries_check4 CHECK (embedded_html IS NULL OR octet_length(embedded_html) <= 2097152),
    CONSTRAINT rss_full_content_entries_source_id_fkey FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE CASCADE,
    CONSTRAINT rss_full_content_entries_current_job_id_fkey FOREIGN KEY (current_job_id) REFERENCES jobs (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX rss_full_content_entries_pending_idx ON rss_full_content_entries (entry_kind, source_id, activation_generation, first_seen_at, current_job_id);
