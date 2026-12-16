-- 单点登录：一个身份提供方的 subject 显式绑定到一个账号（0056）。
--
-- 绑定由账号本人建立：先用密码登录，再走一遍 SSO，回调核对是同一个人。
-- 绝不按 email 这类可变声明自动关联——那等于让身份提供方的一个字段直接决定
-- 「这是哪个账号」；也不让管理员替别人绑，那是一条冒充任何人登录的路。
CREATE TABLE oidc_identities (
    issuer VARCHAR(255) NOT NULL,
    subject VARCHAR(255) NOT NULL,
    user_id BINARY(16) NOT NULL,
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    CONSTRAINT oidc_identities_pkey PRIMARY KEY (issuer, subject),
    CONSTRAINT oidc_identities_issuer_user_id_key UNIQUE (issuer, user_id),
    CONSTRAINT oidc_identities_user_id_fkey FOREIGN KEY (user_id) REFERENCES users (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

-- 一次登录尝试的临时状态：授权码换令牌之前，state/nonce/PKCE verifier 都得先落着。
-- 短命、一次性——回调一到就删（成功）或者过期扫走（半途弃单）。
CREATE TABLE oidc_flows (
    state VARCHAR(255) PRIMARY KEY,
    nonce VARCHAR(255) NOT NULL,
    verifier VARCHAR(255) NOT NULL,
    -- 绑定流程：发起它的已登录账号。回调时这个浏览器里的会话必须还是他。空 = 登录流程
    link_user_id BINARY(16),
    expires_at DATETIME(6) NOT NULL,
    CONSTRAINT oidc_flows_link_user_id_fkey FOREIGN KEY (link_user_id) REFERENCES users (id) ON DELETE CASCADE
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX oidc_flows_expiry_idx ON oidc_flows (expires_at);
