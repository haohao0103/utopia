-- `wide` 语料的行。DDL 在 wide.sql，两者一起加载。
--
-- 随机值全部由行号和固定列种子决定，不依赖会话随机状态：
-- **两轮的分数要可比，语料自己先不能变**。

USE dw;

DROP TEMPORARY TABLE IF EXISTS bench_calc;
DROP TEMPORARY TABLE IF EXISTS bench_money;
DROP TEMPORARY TABLE IF EXISTS bench_base;
DROP TEMPORARY TABLE IF EXISTS bench_seq;

CREATE TEMPORARY TABLE bench_seq (i INTEGER PRIMARY KEY);
INSERT INTO bench_seq (i)
SELECT ones.n + tens.n * 10 + hundreds.n * 100 + thousands.n * 1000 + ten_thousands.n * 10000 + 1
  FROM (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) ones
 CROSS JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) tens
 CROSS JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) hundreds
 CROSS JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) thousands
 CROSS JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3 UNION ALL SELECT 4
        UNION ALL SELECT 5 UNION ALL SELECT 6 UNION ALL SELECT 7 UNION ALL SELECT 8 UNION ALL SELECT 9) ten_thousands;

INSERT INTO dim_shop
SELECT i,
       CONCAT(
         ELT(1 + ROUND(RAND(i + 2001) * 7),
             '京东自营','天猫旗舰','拼多多','唯品会','苏宁','小米','华为','安踏'),
         ELT(1 + ROUND(RAND(i + 2002) * 3), '旗舰店','专营店','官方店','工厂店'),
         i),
       100000 + ROUND(RAND(i + 2003) * 899),
       ELT(1 + ROUND(RAND(i + 2004) * 7), '广东','浙江','江苏','上海','北京','山东','四川','福建'),
       1 + ROUND(RAND(i + 2005) * 4),
       DATE_ADD('2019-01-01', INTERVAL ROUND(RAND(i + 2006) * 2000) DAY)
  FROM bench_seq
 WHERE i <= 200;

-- 先物化随机列。后续金额、状态和时间都引用同一份值，避免优化器展开表达式后
-- 同一行的 RAND() 被重复求值。
CREATE TEMPORARY TABLE bench_base AS
SELECT i,
       FLOOR((i - 1) / 2) + 1 AS ord_id,
       MOD(i - 1, 2) + 1 AS ord_ln,
       1 + ROUND(RAND(i + 1001) * 4999) AS buyer_id,
       1 + ROUND(RAND(i + 1002) * 199) AS shop_id,
       1 + ROUND(RAND(i + 1003) * 49) AS cat_id,
       1 + ROUND(RAND(i + 1004) * 4) AS qty,
       1000 + ROUND(RAND(i + 1005) * 49000) AS unit_price,
       RAND(i + 1006) AS r_test,
       RAND(i + 1007) AS r_pay,
       RAND(i + 1008) AS r_disc,
       RAND(i + 1009) AS r_cpn,
       RAND(i + 1010) AS r_rfnd,
       RAND(i + 1011) AS r_chnl,
       RAND(i + 1012) AS r_1st,
       RAND(i + 1013) AS r_misc,
       DATE_ADD('2025-01-01', INTERVAL ROUND(RAND(i + 1014) * 364) DAY) AS d_crt
  FROM bench_seq
 WHERE i <= 60000;

CREATE TEMPORARY TABLE bench_money AS
SELECT b.*,
       unit_price * qty AS amt_item,
       ROUND(unit_price * qty * r_disc * 0.2) AS amt_disc,
       CASE WHEN r_cpn < 0.3 THEN ROUND(500 + r_cpn * 6000) ELSE 0 END AS amt_cpn,
       -- 满 99 元包邮：一条真实的业务规则，schema 里同样一个字都没有
       CASE WHEN unit_price * qty >= 9900 THEN 0
            ELSE ROUND(500 + r_misc * 1000) END AS amt_frght,
       CASE WHEN r_test < 0.02 THEN 1 ELSE 0 END AS is_test,
       -- 未付 15% / 已付 78% / 部分退 4% / 全退 3%
       CASE WHEN r_pay < 0.15 THEN 0
            WHEN r_pay < 0.93 THEN 1
            WHEN r_pay < 0.97 THEN 2
            ELSE 3 END AS pay_st
  FROM bench_base b;

CREATE TEMPORARY TABLE bench_calc AS
SELECT m.*,
       amt_item + amt_frght AS amt_total,
       GREATEST(amt_item - amt_disc - amt_cpn + amt_frght, 0) AS amt_pay
  FROM bench_money m;

INSERT INTO dwd_ord_dtl (
    ord_id, ord_ln, buyer_id, seller_id, shop_id, item_id, sku_id, cat_id, cat_id_l1,
    addr_id, pay_id, promo_id, cpn_id, lgst_id,
    amt_total, amt_pay, amt_item, amt_frght, amt_disc, amt_cpn, amt_rfnd, amt_tax,
    amt_cost, amt_pt, price_old, qty, qty_rfnd, wt_g,
    ord_st, pay_st, lgst_st, rfnd_st, is_test, is_gift, is_presale, is_1st, flg_r,
    chnl, pay_mtd, dt_crt, dt_pay, dt_shp, dt_fin, dt_rfnd, stat_dt,
    shop_nm, cat_nm, cat_nm_l1, item_nm, brand_nm, prov, city, buyer_lvl, src, dev,
    ver, rmk, ext
)
SELECT ord_id, ord_ln, buyer_id,
       100000 + MOD(shop_id, 900) AS seller_id,
       shop_id,
       900000 + cat_id * 1000 + ROUND(r_misc * 999) AS item_id,
       9000000 + ROUND(r_misc * 99999) AS sku_id,
       cat_id,
       1 + MOD(cat_id, 8) AS cat_id_l1,
       500000 + buyer_id AS addr_id,
       CASE WHEN pay_st > 0 THEN 7000000 + i END AS pay_id,
       CASE WHEN r_disc > 0.6 THEN 300 + ROUND(r_disc * 40) END AS promo_id,
       CASE WHEN amt_cpn > 0 THEN 800 + ROUND(r_cpn * 90) END AS cpn_id,
       CASE WHEN pay_st > 0 THEN 6000000 + i END AS lgst_id,

       amt_total, amt_pay, amt_item, amt_frght, amt_disc, amt_cpn,
       -- 退款只发生在部分退与全退上
       CASE WHEN pay_st = 3 THEN amt_pay
            WHEN pay_st = 2 THEN ROUND(amt_pay * (0.2 + r_rfnd * 0.4))
            ELSE 0 END AS amt_rfnd,
       ROUND(amt_pay * 0.06) AS amt_tax,
       ROUND(amt_item * (0.5 + r_misc * 0.25)) AS amt_cost,
       ROUND(r_misc * 500) AS amt_pt,
       NULL AS price_old,
       qty,
       CASE WHEN pay_st = 3 THEN qty
            WHEN pay_st = 2 THEN GREATEST(ROUND(qty * 0.5), 1)
            ELSE 0 END AS qty_rfnd,
       ROUND(100 + r_misc * 4900) AS wt_g,

       -- 状态白名单：**有效订单是 2/3/4**，而 1 与 5 从没付过钱、6 已全退
       CASE WHEN pay_st = 0 THEN CASE WHEN r_misc < 0.6 THEN 1 ELSE 5 END
            WHEN pay_st = 1 THEN CASE WHEN r_misc < 0.2 THEN 2
                                      WHEN r_misc < 0.5 THEN 3 ELSE 4 END
            WHEN pay_st = 2 THEN 4
            ELSE 6 END AS ord_st,
       pay_st,
       CASE WHEN pay_st = 0 THEN 0 WHEN r_misc < 0.3 THEN 1 ELSE 2 END AS lgst_st,
       CASE WHEN pay_st = 2 THEN 1 WHEN pay_st = 3 THEN 2 ELSE 0 END AS rfnd_st,
       is_test,
       CASE WHEN r_misc < 0.03 THEN 1 ELSE 0 END AS is_gift,
       CASE WHEN r_misc > 0.95 THEN 1 ELSE 0 END AS is_presale,
       CASE WHEN r_1st < 0.18 THEN 1 ELSE 0 END AS is_1st,
       CASE WHEN pay_st IN (2, 3) THEN 1 ELSE 0 END AS flg_r,
       1 + FLOOR(r_chnl * 4) AS chnl,
       1 + FLOOR(r_misc * 4) AS pay_mtd,

       DATE_ADD(d_crt, INTERVAL ROUND(r_misc * 86400) SECOND) AS dt_crt,
       CASE WHEN pay_st > 0
            THEN DATE_ADD(d_crt, INTERVAL ROUND((r_misc + 0.1) * 86400) SECOND) END AS dt_pay,
       CASE WHEN pay_st > 0 AND r_misc > 0.3
            THEN DATE_ADD(d_crt, INTERVAL 1 DAY) END AS dt_shp,
       CASE WHEN pay_st IN (1, 2) AND r_misc > 0.5
            THEN DATE_ADD(d_crt, INTERVAL 4 DAY) END AS dt_fin,
       CASE WHEN pay_st IN (2, 3)
            THEN DATE_ADD(d_crt, INTERVAL 9 DAY) END AS dt_rfnd,
       d_crt AS stat_dt,

       s.shop_nm,
       ELT(1 + MOD(cat_id, 20),
           '手机','笔记本','平板','耳机','智能手表','空调','冰箱','洗衣机','面膜','口红',
           '洗发水','牛奶','坚果','咖啡','运动鞋','卫衣','连衣裙','背包','图书','玩具') AS cat_nm,
       ELT(1 + MOD(cat_id, 8),
           '数码','家电','美妆','食品','服饰','运动','图书','母婴') AS cat_nm_l1,
       CONCAT(
         ELT(1 + FLOOR(r_misc * 6), '旗舰','轻薄','便携','家用','专业','入门'),
         '款商品', 900000 + cat_id * 1000) AS item_nm,
       ELT(1 + FLOOR(r_misc * 9),
           '华为','小米','苹果','三星','美的','海尔','欧莱雅','雀巢',NULL) AS brand_nm,
       ELT(1 + FLOOR(r_chnl * 20),
           '广东','浙江','江苏','山东','河南','四川','湖北','湖南','河北','福建',
           '安徽','陕西','江西','辽宁','重庆','北京','上海','天津','广西','云南') AS prov,
       ELT(1 + FLOOR(r_chnl * 20),
           '深圳','广州','杭州','南京','济南','郑州','成都','武汉','长沙','石家庄',
           '福州','合肥','西安','南昌','沈阳','重庆','北京','上海','天津','南宁') AS city,
       1 + FLOOR(r_1st * 5) AS buyer_lvl,
       ELT(1 + FLOOR(r_chnl * 6), 'search','feed','push','ad','direct','share') AS src,
       ELT(1 + FLOOR(r_misc * 4), 'ios','android','pc','h5') AS dev,

       1 AS ver,
       CASE WHEN r_misc < 0.05
            THEN CONCAT('客服备注：', ROUND(r_misc * 1000)) END AS rmk,
       CONCAT('{"ab":"', 1 + ROUND(r_misc * 3), '"}') AS ext
  FROM bench_calc c
  JOIN dim_shop s ON s.shop_id = c.shop_id;

DROP TEMPORARY TABLE bench_calc;
DROP TEMPORARY TABLE bench_money;
DROP TEMPORARY TABLE bench_base;
DROP TEMPORARY TABLE bench_seq;

ANALYZE TABLE dwd_ord_dtl, dim_shop;