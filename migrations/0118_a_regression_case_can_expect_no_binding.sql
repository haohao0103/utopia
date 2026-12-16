-- 0061: no binding is an expectation, not a synthetic ontology property.
ALTER TABLE ontology_regression_cases MODIFY COLUMN expected_property_id BINARY(16) NULL;

ALTER TABLE ontology_regression_cases MODIFY COLUMN expected_direction VARCHAR(32) NULL;

ALTER TABLE ontology_regression_cases ADD CONSTRAINT ontology_regression_cases_complete_target
        CHECK ((expected_property_id IS NULL) = (expected_direction IS NULL));

-- The existing unique constraint still deduplicates bound expectations. NULLs need
-- their own uniqueness rule, including concurrent confirmations of the same case.
ALTER TABLE ontology_regression_cases ADD COLUMN live_ontology_regression_cases_none TINYINT AS (IF(expected_property_id IS NULL, 1, NULL)) STORED;

CREATE UNIQUE INDEX ontology_regression_cases_none ON ontology_regression_cases (kb_id, statement_id, live_ontology_regression_cases_none);
