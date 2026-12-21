-- TPC-H on MySQL/OB：映射测量台的第一份语料（#501）
--
-- **数据不按 TPC-H 的生成规范来。** 那份规范值钱的地方是 schema 与 22 条查询——
-- 查询里写死了「收入」在这个 schema 上就是 sum(l_extendedprice * (1 - l_discount))，
-- 真值从那里抄，不是谁拍的脑袋。而行是怎么长出来的对打分毫无影响：探索只读
-- schema 不读数据，打分时 gold 与提议跑在同一批行上，比的是两个数一不一样。
-- 所以用数字辅助表造几万行，跑得快、装得下、可重放。
--
-- 表与列名照规范原样，包括 *_comment 那几列——它们是**数据列**（一段随机文本），
-- 与我们另外加的列注释是两回事。留着，因为真实库里也有这种名字唬人的列，
-- 探索会不会把 l_comment 当维度提出来是要量的事情之一。
--
-- 列注释单独在 tpch.comments.sql 里，不加载就是一份没有注释的同构语料。
-- 真实库里注释是模型最主要的线索，分开就能量出它值多少分。

DROP DATABASE IF EXISTS tpch;
CREATE DATABASE tpch CHARACTER SET utf8mb4;
USE tpch;

CREATE TABLE region (
    r_regionkey INTEGER PRIMARY KEY,
    r_name      CHAR(25) NOT NULL,
    r_comment   VARCHAR(152)
);

CREATE TABLE nation (
    n_nationkey INTEGER PRIMARY KEY,
    n_name      CHAR(25) NOT NULL,
    n_regionkey INTEGER NOT NULL,
    n_comment   VARCHAR(152),
    CONSTRAINT fk_nation_region FOREIGN KEY (n_regionkey) REFERENCES region(r_regionkey)
);

CREATE TABLE supplier (
    s_suppkey   INTEGER PRIMARY KEY,
    s_name      CHAR(25) NOT NULL,
    s_address   VARCHAR(40) NOT NULL,
    s_nationkey INTEGER NOT NULL,
    s_phone     CHAR(15) NOT NULL,
    s_acctbal   DECIMAL(15,2) NOT NULL,
    s_comment   VARCHAR(101),
    CONSTRAINT fk_supplier_nation FOREIGN KEY (s_nationkey) REFERENCES nation(n_nationkey)
);

CREATE TABLE customer (
    c_custkey    INTEGER PRIMARY KEY,
    c_name       VARCHAR(25) NOT NULL,
    c_address    VARCHAR(40) NOT NULL,
    c_nationkey  INTEGER NOT NULL,
    c_phone      CHAR(15) NOT NULL,
    c_acctbal    DECIMAL(15,2) NOT NULL,
    c_mktsegment CHAR(10) NOT NULL,
    c_comment    VARCHAR(117),
    CONSTRAINT fk_customer_nation FOREIGN KEY (c_nationkey) REFERENCES nation(n_nationkey)
);

CREATE TABLE part (
    p_partkey     INTEGER PRIMARY KEY,
    p_name        VARCHAR(55) NOT NULL,
    p_mfgr        CHAR(25) NOT NULL,
    p_brand       CHAR(10) NOT NULL,
    p_type        VARCHAR(25) NOT NULL,
    p_size        INTEGER NOT NULL,
    p_container   CHAR(10) NOT NULL,
    p_retailprice DECIMAL(15,2) NOT NULL,
    p_comment     VARCHAR(23)
);

CREATE TABLE partsupp (
    ps_partkey    INTEGER NOT NULL,
    ps_suppkey    INTEGER NOT NULL,
    ps_availqty   INTEGER NOT NULL,
    ps_supplycost DECIMAL(15,2) NOT NULL,
    ps_comment    VARCHAR(199),
    PRIMARY KEY (ps_partkey, ps_suppkey),
    KEY idx_partsupp_supplier (ps_suppkey),
    CONSTRAINT fk_partsupp_part FOREIGN KEY (ps_partkey) REFERENCES part(p_partkey),
    CONSTRAINT fk_partsupp_supplier FOREIGN KEY (ps_suppkey) REFERENCES supplier(s_suppkey)
);

CREATE TABLE orders (
    o_orderkey      INTEGER PRIMARY KEY,
    o_custkey       INTEGER NOT NULL,
    o_orderstatus   CHAR(1) NOT NULL,
    o_totalprice    DECIMAL(15,2) NOT NULL,
    o_orderdate     DATE NOT NULL,
    o_orderpriority CHAR(15) NOT NULL,
    o_clerk         CHAR(15) NOT NULL,
    o_shippriority  INTEGER NOT NULL,
    o_comment       VARCHAR(79),
    KEY idx_orders_customer (o_custkey),
    CONSTRAINT fk_orders_customer FOREIGN KEY (o_custkey) REFERENCES customer(c_custkey)
);

CREATE TABLE lineitem (
    l_orderkey      INTEGER NOT NULL,
    l_partkey       INTEGER NOT NULL,
    l_suppkey       INTEGER NOT NULL,
    l_linenumber    INTEGER NOT NULL,
    l_quantity      DECIMAL(15,2) NOT NULL,
    l_extendedprice DECIMAL(15,2) NOT NULL,
    l_discount      DECIMAL(15,2) NOT NULL,
    l_tax           DECIMAL(15,2) NOT NULL,
    l_returnflag    CHAR(1) NOT NULL,
    l_linestatus    CHAR(1) NOT NULL,
    l_shipdate      DATE NOT NULL,
    l_commitdate    DATE NOT NULL,
    l_receiptdate   DATE NOT NULL,
    l_shipinstruct  CHAR(25) NOT NULL,
    l_shipmode      CHAR(10) NOT NULL,
    l_comment       VARCHAR(44),
    PRIMARY KEY (l_orderkey, l_linenumber),
    KEY idx_lineitem_partsupp (l_partkey, l_suppkey),
    CONSTRAINT fk_lineitem_order FOREIGN KEY (l_orderkey) REFERENCES orders(o_orderkey),
    CONSTRAINT fk_lineitem_partsupp FOREIGN KEY (l_partkey, l_suppkey)
        REFERENCES partsupp(ps_partkey, ps_suppkey)
);

-- ---------------------------------------------------------------- 行
--
-- RAND(i + 固定种子) 不依赖会话随机状态，同一份语料每次生成得一模一样：
-- **两轮探索的分数要可比**，语料自己先不能变。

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

INSERT INTO region VALUES
  (0, 'AFRICA',      'lar deposits. blithely final packages cajole'),
  (1, 'AMERICA',     'hs use ironic, even requests'),
  (2, 'ASIA',        'ges. thinly even pinto beans ca'),
  (3, 'EUROPE',      'ly final courts cajole furiously final excuse'),
  (4, 'MIDDLE EAST', 'uickly special accounts cajole carefully blithely close requests');

INSERT INTO nation (n_nationkey, n_name, n_regionkey) VALUES
  (0,'ALGERIA',0),(1,'ARGENTINA',1),(2,'BRAZIL',1),(3,'CANADA',1),(4,'EGYPT',4),
  (5,'ETHIOPIA',0),(6,'FRANCE',3),(7,'GERMANY',3),(8,'INDIA',2),(9,'INDONESIA',2),
  (10,'IRAN',4),(11,'IRAQ',4),(12,'JAPAN',2),(13,'JORDAN',4),(14,'KENYA',0),
  (15,'MOROCCO',0),(16,'MOZAMBIQUE',0),(17,'PERU',1),(18,'CHINA',2),(19,'ROMANIA',3),
  (20,'SAUDI ARABIA',4),(21,'VIETNAM',2),(22,'RUSSIA',3),(23,'UNITED KINGDOM',3),
  (24,'UNITED STATES',1);
UPDATE nation SET n_comment = CONCAT('final accounts wake ', TRIM(n_name));

INSERT INTO supplier
SELECT i,
       CONCAT('Supplier#', LPAD(CAST(i AS CHAR), 9, '0')),
       LEFT(MD5(CAST(i AS CHAR)), 20),
       ROUND(RAND(i + 101) * 24),
       CONCAT('27-', LPAD(CAST(ROUND(100 + RAND(i + 102) * 899) AS CHAR), 3, '0'), '-',
                    LPAD(CAST(ROUND(100 + RAND(i + 103) * 899) AS CHAR), 3, '0'), '-',
                    LPAD(CAST(ROUND(1000 + RAND(i + 104) * 8999) AS CHAR), 4, '0')),
       ROUND(RAND(i + 105) * 10000 - 1000, 2),
       'each slyly above the careful'
  FROM bench_seq
 WHERE i <= 100;

INSERT INTO customer
SELECT i,
       CONCAT('Customer#', LPAD(CAST(i AS CHAR), 9, '0')),
       LEFT(MD5(CONCAT(CAST(i AS CHAR), 'a')), 25),
       ROUND(RAND(i + 201) * 24),
       CONCAT('25-', LPAD(CAST(ROUND(100 + RAND(i + 202) * 899) AS CHAR), 3, '0'), '-',
                    LPAD(CAST(ROUND(100 + RAND(i + 203) * 899) AS CHAR), 3, '0'), '-',
                    LPAD(CAST(ROUND(1000 + RAND(i + 204) * 8999) AS CHAR), 4, '0')),
       ROUND(RAND(i + 205) * 10000 - 1000, 2),
       ELT(1 + ROUND(RAND(i + 206) * 4), 'AUTOMOBILE','BUILDING','FURNITURE','MACHINERY','HOUSEHOLD'),
       'requests wake fluffily'
  FROM bench_seq
 WHERE i <= 1500;

INSERT INTO part
SELECT i,
       CONCAT(
         ELT(1 + ROUND(RAND(i + 301) * 4), 'almond','antique','blush','burnished','cornflower'), ' ',
         ELT(1 + ROUND(RAND(i + 302) * 4), 'azure','chocolate','dim','frosted','ghost'), ' ',
         ELT(1 + ROUND(RAND(i + 303) * 4), 'lace','metallic','powder','rose','steel')),
       CONCAT('Manufacturer#', 1 + ROUND(RAND(i + 304) * 4)),
       CONCAT('Brand#', 1 + ROUND(RAND(i + 305) * 4), 1 + ROUND(RAND(i + 306) * 4)),
       CONCAT(
         ELT(1 + ROUND(RAND(i + 307) * 5), 'STANDARD','SMALL','MEDIUM','LARGE','ECONOMY','PROMO'), ' ',
         ELT(1 + ROUND(RAND(i + 308) * 4), 'ANODIZED','BURNISHED','PLATED','POLISHED','BRUSHED'), ' ',
         ELT(1 + ROUND(RAND(i + 309) * 4), 'TIN','NICKEL','BRASS','STEEL','COPPER')),
       1 + ROUND(RAND(i + 310) * 49),
       CONCAT(
         ELT(1 + ROUND(RAND(i + 311) * 4), 'SM','LG','MED','JUMBO','WRAP'), ' ',
         ELT(1 + ROUND(RAND(i + 312) * 4), 'CASE','BOX','BAG','JAR','PKG')),
       ROUND(90 + MOD(i, 2000) * 0.5 + RAND(i + 313) * 10, 2),
       'final deposits'
  FROM bench_seq
 WHERE i <= 2000;

-- 每个零件四个供应商（规范是 SUPPLIER_PER_PART = 4）
INSERT INTO partsupp
SELECT p.p_partkey,
       1 + MOD(p.p_partkey * 7 + s.n * 23, 100),
       ROUND(RAND(p.p_partkey + s.n * 100003 + 401) * 9999),
       ROUND(1 + RAND(p.p_partkey + s.n * 100003 + 402) * 1000, 2),
       'careful accounts sleep'
  FROM part p
  JOIN (SELECT 0 n UNION ALL SELECT 1 UNION ALL SELECT 2 UNION ALL SELECT 3) s;

INSERT INTO orders
SELECT i,
       1 + ROUND(RAND(i + 501) * 1499),
       'O',
       0,                                            -- 明细生成完再回填
       DATE_ADD('1992-01-01', INTERVAL ROUND(RAND(i + 502) * 2520) DAY),
       ELT(1 + ROUND(RAND(i + 503) * 4), '1-URGENT','2-HIGH','3-MEDIUM','4-NOT SPECIFIED','5-LOW'),
       CONCAT('Clerk#', LPAD(CAST(1 + ROUND(RAND(i + 504) * 99) AS CHAR), 9, '0')),
       0,
       'slyly special requests'
  FROM bench_seq
 WHERE i <= 15000;

-- 明细。**数值关系要立得住**：l_extendedprice = l_quantity × p_retailprice，
-- 折扣 0–0.10、税 0–0.08，都照规范的取值域——Q1 的 disc_price 与 charge
-- 两条口径全建在这三列上，随便填的话真值算出来的数没有意义。
--
-- returnflag / linestatus 按 shipdate 定，也是规范的规则：1995-06-17 之前
-- 发的是已结（F，退货 R 或已收 A），之后是在途（O，N）。Q1 正是按这两列分组。
CREATE TEMPORARY TABLE bench_ps AS
SELECT row_number() OVER (ORDER BY ps_partkey, ps_suppkey) AS rn,
       ps_partkey, ps_suppkey
  FROM partsupp;

CREATE TEMPORARY TABLE bench_raw AS
SELECT o.o_orderkey,
       o.o_orderdate,
       ln.n AS l_linenumber,
       1 + ROUND(RAND(o.o_orderkey + ln.n * 100003 + 601) * (SELECT COUNT(*) - 1 FROM bench_ps)) AS ps_rn,
       ROUND(1 + RAND(o.o_orderkey + ln.n * 100003 + 602) * 49, 2) AS l_quantity,
       ROUND(RAND(o.o_orderkey + ln.n * 100003 + 603) * 0.10, 2) AS l_discount,
       ROUND(RAND(o.o_orderkey + ln.n * 100003 + 604) * 0.08, 2) AS l_tax,
       DATE_ADD(o.o_orderdate,
                INTERVAL ROUND(1 + RAND(o.o_orderkey + ln.n * 100003 + 605) * 120) DAY) AS l_shipdate
  FROM orders o
  JOIN (SELECT 1 n UNION ALL SELECT 2 UNION ALL SELECT 3
        UNION ALL SELECT 4 UNION ALL SELECT 5 UNION ALL SELECT 6) ln
    ON ln.n <= 1 + ROUND(RAND(o.o_orderkey + 606) * 5);

INSERT INTO lineitem
SELECT r.o_orderkey, ps.ps_partkey, ps.ps_suppkey, r.l_linenumber,
       r.l_quantity,
       ROUND(r.l_quantity * p.p_retailprice, 2),
       r.l_discount,
       r.l_tax,
       CASE WHEN r.l_shipdate <= DATE '1995-06-17'
            THEN ELT(1 + ROUND(RAND(r.o_orderkey + r.l_linenumber * 100003 + 607) * 1), 'R','A')
            ELSE 'N' END,
       CASE WHEN r.l_shipdate <= DATE '1995-06-17' THEN 'F' ELSE 'O' END,
       r.l_shipdate,
       DATE_ADD(r.o_orderdate,
                INTERVAL ROUND(1 + RAND(r.o_orderkey + r.l_linenumber * 100003 + 608) * 90) DAY),
       DATE_ADD(r.l_shipdate,
                INTERVAL ROUND(1 + RAND(r.o_orderkey + r.l_linenumber * 100003 + 609) * 30) DAY),
       ELT(1 + ROUND(RAND(r.o_orderkey + r.l_linenumber * 100003 + 610) * 3),
           'DELIVER IN PERSON','COLLECT COD','NONE','TAKE BACK RETURN'),
       ELT(1 + ROUND(RAND(r.o_orderkey + r.l_linenumber * 100003 + 611) * 6),
           'REG AIR','AIR','RAIL','SHIP','TRUCK','MAIL','FOB'),
       'carefully ironic deposits'
  FROM bench_raw r
  JOIN bench_ps ps ON ps.rn = r.ps_rn
  JOIN part p ON p.p_partkey = ps.ps_partkey;

-- 订单总额回填：含税折后价之和，与规范一致。o_totalprice 与 lineitem
-- 对得上，「订单均价」这类口径才有唯一答案
UPDATE orders o
  JOIN (
    SELECT l_orderkey,
           ROUND(SUM(l_extendedprice * (1 - l_discount) * (1 + l_tax)), 2) AS total,
           CASE WHEN SUM(l_linestatus = 'O') = 0 THEN 'F'
                WHEN SUM(l_linestatus = 'F') = 0 THEN 'O'
                ELSE 'P' END AS status
      FROM lineitem
     GROUP BY l_orderkey
  ) t ON o.o_orderkey = t.l_orderkey
   SET o.o_totalprice = t.total,
       o.o_orderstatus = t.status;

DROP TEMPORARY TABLE bench_raw;
DROP TEMPORARY TABLE bench_ps;
DROP TEMPORARY TABLE bench_seq;

ANALYZE TABLE region, nation, supplier, customer, part, partsupp, orders, lineitem;