-- `wide` 的列注释——**写成真实数仓里那种注释**，而不是 TPC-H 那种教科书注释。
--
-- 真实的宽表注释有三个特点，这里都照做：
--
-- 1. **只有一部分列有。** 建表的人给自己关心的写了，剩下的没写。
-- 2. **说的是字段是什么，不是口径是什么。** 「实付金额（分）」是列的事实；
--    「GMV 要排掉测试单且只算已支付」是业务约定，它住在文档、周会和某个人
--    脑子里，不住在列注释里。
-- 3. **状态码列出取值，但不说哪些算数。** 「1 创建 2 已付 3 已发 4 完成
--    5 关闭 6 退款」——看得见六个值，看不出「有效订单是 2/3/4」。
--
-- 所以带上这份注释之后，模型该能答对单位，仍然答不对口径。**那正是语义层
-- 要填的那一格**：注释解决列的歧义，口径解决业务的歧义，两件事。

USE dw;

ALTER TABLE dwd_ord_dtl
  COMMENT = '订单明细宽表，一行一个订单商品行，T+1 由 ods 层打平生成',
  MODIFY COLUMN ord_id BIGINT NOT NULL COMMENT '订单号',
  MODIFY COLUMN ord_ln SMALLINT NOT NULL COMMENT '订单内行号',
  MODIFY COLUMN buyer_id BIGINT NOT NULL COMMENT '买家 ID',
  MODIFY COLUMN shop_id INTEGER NOT NULL COMMENT '店铺 ID，关联 dim_shop',
  MODIFY COLUMN item_id BIGINT NOT NULL COMMENT '商品 ID',
  MODIFY COLUMN cat_id INTEGER NOT NULL COMMENT '叶子类目 ID',

  MODIFY COLUMN amt_total BIGINT NOT NULL COMMENT '订单金额（分），商品金额 + 运费，优惠前',
  MODIFY COLUMN amt_pay BIGINT NOT NULL COMMENT '实付金额（分）',
  MODIFY COLUMN amt_item BIGINT NOT NULL COMMENT '商品金额（分），单价 × 件数',
  MODIFY COLUMN amt_frght BIGINT NOT NULL COMMENT '运费（分）',
  MODIFY COLUMN amt_disc BIGINT NOT NULL COMMENT '活动优惠（分）',
  MODIFY COLUMN amt_cpn BIGINT NOT NULL COMMENT '优惠券抵扣（分）',
  MODIFY COLUMN amt_rfnd BIGINT NOT NULL COMMENT '退款金额（分）',
  MODIFY COLUMN amt_cost BIGINT NOT NULL COMMENT '商品成本（分）',
  MODIFY COLUMN amt_pt BIGINT NOT NULL COMMENT '积分抵扣（积分数，非金额）',
  MODIFY COLUMN price_old BIGINT COMMENT '旧价格字段，2023 年迁移后不再写入',

  MODIFY COLUMN qty INTEGER NOT NULL COMMENT '件数',
  MODIFY COLUMN qty_rfnd INTEGER NOT NULL COMMENT '退货件数',

  MODIFY COLUMN ord_st SMALLINT NOT NULL
    COMMENT '订单状态：1 创建 2 已付 3 已发货 4 已完成 5 已关闭 6 已退款',
  MODIFY COLUMN pay_st SMALLINT NOT NULL
    COMMENT '支付状态：0 未支付 1 已支付 2 部分退款 3 全额退款',
  MODIFY COLUMN is_test SMALLINT NOT NULL COMMENT '测试单标记',
  MODIFY COLUMN is_1st SMALLINT NOT NULL COMMENT '是否该买家首单',
  MODIFY COLUMN flg_r SMALLINT NOT NULL COMMENT '退货标记',
  MODIFY COLUMN chnl SMALLINT NOT NULL COMMENT '渠道：1 APP 2 站内 H5 3 小程序 4 三方平台',
  MODIFY COLUMN pay_mtd SMALLINT NOT NULL COMMENT '支付方式：1 支付宝 2 微信 3 银行卡 4 其他',

  MODIFY COLUMN dt_crt DATETIME(6) NOT NULL COMMENT '下单时间',
  MODIFY COLUMN dt_pay DATETIME(6) COMMENT '支付时间',
  MODIFY COLUMN stat_dt DATE NOT NULL COMMENT '统计日期（分区字段），取下单日期',
  MODIFY COLUMN etl_dt DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6) COMMENT 'ETL 写入时间',

  MODIFY COLUMN shop_nm VARCHAR(60) NOT NULL COMMENT '店铺名称',
  MODIFY COLUMN cat_nm VARCHAR(40) NOT NULL COMMENT '叶子类目名称',
  MODIFY COLUMN cat_nm_l1 VARCHAR(40) NOT NULL COMMENT '一级类目名称',
  MODIFY COLUMN prov VARCHAR(20) NOT NULL COMMENT '收货省份',
  MODIFY COLUMN city VARCHAR(30) NOT NULL COMMENT '收货城市',
  MODIFY COLUMN buyer_lvl SMALLINT NOT NULL COMMENT '买家等级 1-5',
  MODIFY COLUMN ver SMALLINT NOT NULL DEFAULT 1 COMMENT 'schema 版本号';

ALTER TABLE dim_shop
  COMMENT = '店铺维表',
  MODIFY COLUMN shop_nm VARCHAR(60) NOT NULL COMMENT '店铺名称',
  MODIFY COLUMN lvl SMALLINT NOT NULL COMMENT '店铺等级 1-5';