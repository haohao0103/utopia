-- 0061 cut 2 第一片：人留的例子比较已有对齐结果，不另起模型或调度器。
-- 原陈述、目标属性属于同一个库；删掉它们时例子也消失，避免悬空预期。
CREATE TABLE ontology_regression_cases (
    id BINARY(16) PRIMARY KEY,
    kb_id BINARY(16) NOT NULL,
    statement_id BINARY(16) NOT NULL,
    expected_property_id BINARY(16) NOT NULL,
    expected_direction VARCHAR(32) NOT NULL CONSTRAINT ontology_regression_cases_expected_direction_check CHECK (expected_direction IN ('forward', 'reverse')),
    created_by BINARY(16),
    created_at DATETIME(6) NOT NULL DEFAULT CURRENT_TIMESTAMP(6),
    origin VARCHAR(255) NOT NULL CONSTRAINT ontology_regression_cases_origin_check CHECK (origin IN ('adoption', 'person')),
    last_checked_at DATETIME(6),
    last_result JSON,
    CONSTRAINT ontology_regression_cases_kb_id_statement_id_fkey FOREIGN KEY (kb_id, statement_id) REFERENCES facts(kb_id, id) ON DELETE CASCADE,
    CONSTRAINT ontology_regression_cases_kb_id_expected_property_id_fkey FOREIGN KEY (kb_id, expected_property_id) REFERENCES relation_types(kb_id, id) ON DELETE CASCADE,
    CONSTRAINT ontology_regression_cases_kb_id_statement_id_expected_property_ UNIQUE (kb_id, statement_id, expected_property_id, expected_direction),
    CONSTRAINT ontology_regression_cases_kb_id_fkey FOREIGN KEY (kb_id) REFERENCES knowledge_bases (id) ON DELETE CASCADE,
    CONSTRAINT ontology_regression_cases_created_by_fkey FOREIGN KEY (created_by) REFERENCES users (id) ON DELETE SET NULL
) DEFAULT CHARSET=utf8mb4 COLLATE=utf8mb4_bin;

CREATE INDEX ontology_regression_cases_property ON ontology_regression_cases (kb_id, expected_property_id);

-- [OB-TODO] CREATE TRIGGER ontology_regression_cases_keep_their_kb
-- [OB-TODO]     BEFORE UPDATE OF kb_id ON ontology_regression_cases
-- [OB-TODO]     FOR EACH ROW EXECUTE FUNCTION kb_ownership_is_not_reassigned()
