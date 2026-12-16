-- 0128 建 `advisory_locks` 时没写 COLLATE，两列落到了库默认的 utf8mb4_general_ci，
-- 而锁键是 `SHA2(?, 256)`——它的排序规则跟着会话走（`prepare_session` 固定成
-- utf8mb4_0900_as_cs，与业务列一致）。两个**隐式**排序规则撞在一起就是
-- 1267 Illegal mix of collations，抢锁语句当场失败：凡是要拿锁的路径（勘误复核、
-- 类型对齐、实体合并……）都拿不到锁。
--
-- 锁键是 SHA-256 的十六进制小写串，转换不丢信息；`owner` 同理。
ALTER TABLE `advisory_locks`
    CONVERT TO CHARACTER SET utf8mb4 COLLATE utf8mb4_0900_as_cs;