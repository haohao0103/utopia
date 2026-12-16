#!/bin/bash
# 初始化 OceanBase 里的业务库、owner 账号与可选的受限账号。
# 由 docker-compose 的 db-init 服务在 db 健康后执行一次；既有部署不会自动重跑。
#
# 权限不在这里给受限账号——由迁移授予，那样每次升级都能把新表补进来。
# 这里只负责账号本身存在，且拥有一个可登录的口令。
set -euo pipefail

DB_HOST="${UTOPIA_DB_HOST:-db}"
DB_PORT="${UTOPIA_DB_PORT:-2881}"
DB_NAME="${UTOPIA_DB_NAME:-utopia}"
ROOT_PASSWORD="${OB_TENANT_PASSWORD:-utopia}"
OWNER_PASSWORD="${UTOPIA_DB_PASSWORD:-$ROOT_PASSWORD}"

sql_escape() {
    printf '%s' "$1" | sed "s/'/''/g"
}

ob() {
    obclient -h"$DB_HOST" -P"$DB_PORT" -uroot@test -p"$ROOT_PASSWORD" -e "$1"
}

owner_pw="$(sql_escape "$OWNER_PASSWORD")"
ob "CREATE DATABASE IF NOT EXISTS \`${DB_NAME}\` DEFAULT CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;"
ob "CREATE USER IF NOT EXISTS 'utopia'@'%' IDENTIFIED BY '${owner_pw}';"
ob "ALTER USER 'utopia'@'%' IDENTIFIED BY '${owner_pw}';"
ob "GRANT ALL PRIVILEGES ON \`${DB_NAME}\`.* TO 'utopia'@'%';"

if [ -n "${UTOPIA_APP_DB_PASSWORD:-}" ]; then
    app_pw="$(sql_escape "$UTOPIA_APP_DB_PASSWORD")"
    ob "CREATE USER IF NOT EXISTS 'utopia_app'@'%' IDENTIFIED BY '${app_pw}';"
    ob "ALTER USER 'utopia_app'@'%' IDENTIFIED BY '${app_pw}';"
    ob "GRANT USAGE ON \`${DB_NAME}\`.* TO 'utopia_app'@'%';"
    echo "已创建受限账号 utopia_app"
else
    echo "未设置 UTOPIA_APP_DB_PASSWORD，跳过受限账号创建；应用将以 owner 身份运行。" >&2
fi