-- 一块文字从哪来（0040）：原文写的、扫描页上认出来的、录音里转出来的、模型看图说的。
--
-- 分块之后的一切只吃 `chunks.text`，而一段转写、一段对柱状图的描述，与文件里的一句话进库的
-- 样子一模一样，事后没有任何一列能把它们分开。来源放在分块上：引用这一块的证据共享它的来源，
-- 抽取读的也是这一块。现有的块都是原文，这是真的，默认值就是它。
ALTER TABLE chunks ADD COLUMN origin VARCHAR(255) NOT NULL DEFAULT 'stated';

ALTER TABLE chunks ADD COLUMN origin_model VARCHAR(255) ;

ALTER TABLE chunks ADD COLUMN anchor JSON;

ALTER TABLE chunks ADD CONSTRAINT chunks_origin_check CHECK (origin IN ('stated', 'ocr', 'transcribed', 'described'));

ALTER TABLE chunks ADD CONSTRAINT chunks_anchor_matches_origin CHECK (
    (origin = 'stated' AND anchor IS NULL AND origin_model IS NULL)
    OR (origin = 'ocr' AND JSON_CONTAINS_PATH(anchor, 'one', '$.page'))
    OR (origin = 'transcribed' AND JSON_CONTAINS_PATH(anchor, 'one', '$.start_ms') AND JSON_CONTAINS_PATH(anchor, 'one', '$.end_ms') AND JSON_CONTAINS_PATH(anchor, 'one', '$.speaker'))
    OR (origin = 'described' AND anchor IS NOT NULL)
);

-- 这份文件的字要靠哪一种模型读，而那种模型还没配（0040）。
--
-- 扫描件、图片、录音在没配读取模型时不再解出乱码、也不再重试三次：文件留着，文档停在
-- failed，这一列记下缺的是哪一种。配上之后按这一列把它们重新排进处理队列；读成功了清空
ALTER TABLE documents ADD COLUMN reader_needed VARCHAR(255);

ALTER TABLE documents ADD CONSTRAINT documents_reader_needed_check CHECK (reader_needed IN ('ocr', 'transcribe'));

CREATE INDEX documents_reader_needed_idx ON documents (reader_needed);
