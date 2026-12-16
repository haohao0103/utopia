-- 0100 在 OB 上把 `attested_from` 改成了 VARCHAR(255)：PG 原意只是
-- `ALTER COLUMN attested_from DROP NOT NULL`（允许为空），端口时把「去非空」写成了
-- 「换成字符串列」。读回来的于是是文本，sqlx 按 `Option<DateTime<Utc>>` 解码直接报
-- 「not compatible with SQL type VARCHAR」，凡读这一列的查询全挂。
-- 这里把它还原成时间列；已有的文本值 OB 按可解析的部分转换，解析不了的置空。
ALTER TABLE facts MODIFY COLUMN attested_from DATETIME(6) NULL;