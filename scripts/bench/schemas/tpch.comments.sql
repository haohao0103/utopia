-- TPC-H 的列注释。**单独一个文件，因为它是一个自变量。**
--
-- 真 TPC-H 一条注释都没有，而真实库里注释是探索最主要的线索——
-- `explore_mappings` 把它原样拼进 prompt（`-- {comment}`），提示词还专门
-- 要求「citing column comments」。加载与不加载各跑一轮，两个分数之差
-- 就是注释值多少分。
--
-- **写法上守一条线：注释描述列，不描述口径。** 写「折后收入 =
-- extendedprice × (1 - discount)」等于把真值的 gold SQL 抄给模型，
-- 量出来的就不是它能不能读懂 schema 了。所以只说这一列是什么、
-- 什么单位、取值域多大——真实的 DBA 也就写到这个份上。
--
-- 几列故意不写：地址、电话、以及 *_comment 那几列里除 l_comment 外的。
-- 真实库不会每列都有注释，而「没注释的列会被怎么处理」本身要量。

USE tpch;

ALTER TABLE region
  COMMENT = 'Sales regions; five rows, the top of the geography hierarchy',
  MODIFY COLUMN r_name CHAR(25) NOT NULL
    COMMENT 'Region name (AFRICA, AMERICA, ASIA, EUROPE, MIDDLE EAST)';

ALTER TABLE nation
  COMMENT = 'Countries, each belonging to one region',
  MODIFY COLUMN n_name CHAR(25) NOT NULL COMMENT 'Country name, uppercase',
  MODIFY COLUMN n_regionkey INTEGER NOT NULL COMMENT 'The region this country belongs to';

ALTER TABLE supplier
  COMMENT = 'Suppliers of parts',
  MODIFY COLUMN s_nationkey INTEGER NOT NULL COMMENT 'Country the supplier is based in',
  MODIFY COLUMN s_acctbal DECIMAL(15,2) NOT NULL
    COMMENT 'Account balance in USD; may be negative';

ALTER TABLE customer
  COMMENT = 'Customers placing orders',
  MODIFY COLUMN c_nationkey INTEGER NOT NULL COMMENT 'Country the customer is based in',
  MODIFY COLUMN c_acctbal DECIMAL(15,2) NOT NULL
    COMMENT 'Account balance in USD; may be negative',
  MODIFY COLUMN c_mktsegment CHAR(10) NOT NULL
    COMMENT 'Market segment: AUTOMOBILE, BUILDING, FURNITURE, MACHINERY or HOUSEHOLD';

ALTER TABLE part
  COMMENT = 'Parts catalogue',
  MODIFY COLUMN p_mfgr CHAR(25) NOT NULL COMMENT 'Manufacturer, Manufacturer#1..5',
  MODIFY COLUMN p_brand CHAR(10) NOT NULL
    COMMENT 'Brand, Brand#11..55; a brand belongs to one manufacturer',
  MODIFY COLUMN p_type VARCHAR(25) NOT NULL
    COMMENT 'Material and finish, space separated, e.g. PROMO BRUSHED STEEL',
  MODIFY COLUMN p_size INTEGER NOT NULL COMMENT 'Nominal size, 1..50, unitless',
  MODIFY COLUMN p_container CHAR(10) NOT NULL COMMENT 'Packaging, e.g. SM CASE, JUMBO BOX',
  MODIFY COLUMN p_retailprice DECIMAL(15,2) NOT NULL COMMENT 'List price per unit in USD';

ALTER TABLE partsupp
  COMMENT = 'Which supplier can supply which part, and on what terms',
  MODIFY COLUMN ps_availqty INTEGER NOT NULL
    COMMENT 'Units this supplier currently holds of this part',
  MODIFY COLUMN ps_supplycost DECIMAL(15,2) NOT NULL
    COMMENT 'What we pay this supplier per unit, USD';

ALTER TABLE orders
  COMMENT = 'Customer orders; one row per order, line detail in lineitem',
  MODIFY COLUMN o_custkey INTEGER NOT NULL COMMENT 'Customer who placed the order',
  MODIFY COLUMN o_orderstatus CHAR(1) NOT NULL
    COMMENT 'O = all lines still open, F = all lines fulfilled, P = partially fulfilled',
  MODIFY COLUMN o_totalprice DECIMAL(15,2) NOT NULL
    COMMENT 'Order total in USD, taxed and discounted, equal to the sum over its lines',
  MODIFY COLUMN o_orderdate DATE NOT NULL COMMENT 'Date the order was placed',
  MODIFY COLUMN o_orderpriority CHAR(15) NOT NULL COMMENT 'Priority, 1-URGENT .. 5-LOW',
  MODIFY COLUMN o_clerk CHAR(15) NOT NULL COMMENT 'Clerk who took the order';

ALTER TABLE lineitem
  COMMENT = 'Order lines; the fact table. One row per part on an order',
  MODIFY COLUMN l_orderkey INTEGER NOT NULL COMMENT 'The order this line belongs to',
  MODIFY COLUMN l_partkey INTEGER NOT NULL COMMENT 'The part sold on this line',
  MODIFY COLUMN l_suppkey INTEGER NOT NULL COMMENT 'The supplier that supplied it',
  MODIFY COLUMN l_linenumber INTEGER NOT NULL
    COMMENT 'Position of this line within its order, 1-based',
  MODIFY COLUMN l_quantity DECIMAL(15,2) NOT NULL COMMENT 'Units sold on this line',
  MODIFY COLUMN l_extendedprice DECIMAL(15,2) NOT NULL
    COMMENT 'Line amount in USD before discount and tax: units × the part list price',
  MODIFY COLUMN l_discount DECIMAL(15,2) NOT NULL
    COMMENT 'Discount granted on this line as a fraction, 0.00 to 0.10',
  MODIFY COLUMN l_tax DECIMAL(15,2) NOT NULL
    COMMENT 'Tax rate applied to this line as a fraction, 0.00 to 0.08',
  MODIFY COLUMN l_returnflag CHAR(1) NOT NULL
    COMMENT 'R = returned by the customer, A = accepted, N = not yet settled',
  MODIFY COLUMN l_linestatus CHAR(1) NOT NULL COMMENT 'F = fulfilled, O = still open',
  MODIFY COLUMN l_shipdate DATE NOT NULL COMMENT 'Date the line shipped',
  MODIFY COLUMN l_commitdate DATE NOT NULL COMMENT 'Date we committed to the customer',
  MODIFY COLUMN l_receiptdate DATE NOT NULL
    COMMENT 'Date the customer received it; later than commitdate means late',
  MODIFY COLUMN l_shipmode CHAR(10) NOT NULL
    COMMENT 'Carrier mode: REG AIR, AIR, RAIL, SHIP, TRUCK, MAIL or FOB',
  MODIFY COLUMN l_shipinstruct CHAR(25) NOT NULL COMMENT 'Handling instruction on the shipment',
  MODIFY COLUMN l_comment VARCHAR(44) COMMENT 'Free-text remark typed by staff; no analytical meaning';