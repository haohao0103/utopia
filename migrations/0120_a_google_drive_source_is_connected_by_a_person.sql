-- Google Drive 来源（0074）：由一个人授权连上，按他选的文件夹同步。
--
-- 一次连接尝试的临时状态：授权码换令牌之前，state 与 PKCE verifier 得先落着，
-- 还要记下是谁、替哪个来源发起的——回调时这个浏览器里的会话必须还是他。
-- 短命、一次性：回调一到就删，半途弃单的过期扫走。与 oidc_flows 同一个形状。
CREATE TABLE IF NOT EXISTS google_drive_flows (
    state VARCHAR(255) PRIMARY KEY,
    verifier VARCHAR(255) NOT NULL,
    user_id BINARY(16) NOT NULL,
    source_id BINARY(16) NOT NULL,
    expires_at DATETIME(6) NOT NULL,
    CONSTRAINT google_drive_flows_user_id_fkey FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE,
    CONSTRAINT google_drive_flows_source_id_fkey FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX google_drive_flows_expiry_idx ON google_drive_flows (expires_at);

-- 每个文件上一次摄入时 Drive 给的变更标记：二进制文件是 md5Checksum，Google 文档
-- 没有 md5，用 modifiedTime。**不能靠内容哈希判「没变」**：Docs/Sheets/Slides 每次
-- 导出成 Office 格式，压缩包里的时间戳都不同，哈希每轮都变，每轮都会重新抽取。
-- 标记没变、文档还在，就连下载都省了。
CREATE TABLE IF NOT EXISTS google_drive_files (
    source_id BINARY(16) NOT NULL,
    file_id VARCHAR(255) NOT NULL,
    marker VARCHAR(255) NOT NULL,
    CONSTRAINT google_drive_files_pkey PRIMARY KEY (source_id, file_id),
    CONSTRAINT google_drive_files_source_id_fkey FOREIGN KEY (source_id) REFERENCES sources (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;
