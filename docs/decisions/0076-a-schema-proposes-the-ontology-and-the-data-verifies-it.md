# 0076 · A schema proposes the ontology and the data verifies it

- **Status**: Implemented (cuts 1–4) · accepted 2026-12-02 · open: cut 5 (deferred)
- **Written**: 2026-12-02 (conventions in the [README](README.md))
- **Related**: [0036](0036-exploration-aligns-a-schema-to-the-ontology.md) named exploration as alignment and left the cross-source parts unbuilt; this record takes its decisions 5 and 6 to their end and delivers the proposal half of #554. [0061](0061-the-ontology-is-proposed-from-the-open-graph-and-judged-by-its-questions.md) built the document road (open graph → agent → proposals → adoption); this is the schema road into the same queue and the same `adopt()`. [0012](0012-the-ontology-is-a-contract-not-a-suggestion.md) is the red line both roads keep: only adoption writes the ontology. [0011](0011-a-mapping-is-not-a-fact.md) keeps metric definitions in `concept_mappings` with their own review; this record does not touch that. The agent's memory of what it has seen (0061 cut 1.1, `ontology_agent_reviews`) is reused for rejected relation candidates. Ported from NVIDIA Auto Ontology (Apache-2.0): its profiling, one-table-one-term discipline, and data-verified semantic foreign keys.

> A profile platform wants "tables + sample rows + business documents → a first ontology". The document road exists (0044 → 0061). The schema road does not: exploration proposes metric mappings into `concept_mappings`, and where the base lacks the Metric/Dimension classes it silently creates them — an agent path that writes the ontology, which 0036 decision 6 forbids. Nothing reads what the data itself says about a column (uniqueness, enums, formats), and nothing verifies an inferred relation against the rows before proposing it.

## What exists

`explore_mappings` reads mounted schemas through `QueryEngine::fetch_schema` (column comments, single-column PK/FK marks), writes a data description, and proposes metric/dimension mappings into `concept_mappings` (0011 review). `ensure_concept_types` inserts Metric/Dimension directly when missing. `ontology_proposals` holds the 0061 agent's proposals (`proposed_by` ∈ suggest | agent) with `serves`, `signatures`, one row per element key; `adopt()` creates the element in one transaction with regression cases and re-alignment. `ontology_agent_reviews` remembers what the agent has seen so a rejected shape is not proposed again. No table stores column statistics; no code joins two tables to test a candidate relation.

## Decisions

**1. Exploration proposes ontology elements; it never writes them.** `ensure_concept_types` is retired from the exploration path. A table becomes an `entity_types` proposal, its columns `attribute_types` proposals, verified joins `relation_types` proposals — all into `ontology_proposals` with `proposed_by = 'exploration'`, adopted through the same `adopt()` as the document road. Metric/dimension mappings keep flowing into `concept_mappings` unchanged (0011); when the base has no Metric/Dimension class, the mapping proposal is dropped with the existing `type` reason and the ontology proposals say which classes are missing — the person adopts them, then re-runs. This is 0036 decisions 5–6 completed: the agent's confidence never writes a contract.

**2. A column profile is evidence, computed by SQL, not by the model.** A `profile_schema` job samples at most 1,000 rows per table through the engine's read-only, timed `execute` and writes `column_profiles`: sampled rows, distinct ratio (≥ 95% reads as unique), null ratio, low-cardinality distinct values (at most 20, never sampled for high-cardinality columns), a detected date format, numeric min/max. Postgres and MySQL first; other engines run the same ANSI aggregates where they parse. The profile feeds the proposal prompt and the review card; the model judges, SQL counts. Sampled values are shown to reviewers of the same base only — the same exposure as query results already have.

**3. One table, one class; every column belongs somewhere.** The per-table proposal prompt follows the ported discipline: propose one class per table unless the table is clearly a junction or an extension of another; every column is assigned either to an attribute proposal or explicitly to the key/join evidence — no column silently ignored. Before naming a new class the model sees the nearest existing classes (vector shortlist, as alignment does) and the unbound signatures of 0061, and prefers `map_to` when the meaning matches. Every proposal carries `serves` (the competency questions its signatures touch), `payload.source` (`datasource_id`, source name, `schema.table`, column or expression) and `evidence` (the profile numbers and sample values behind it).

**4. A relation is proposed only if the data verifies it.** Three gates, in order, ported from Auto Ontology's `semantic_fk`: (a) declared foreign keys (`references_table`) are candidates first; (b) value containment — the referencing column's sampled distinct values are contained in the referenced key's; (c) a join probe (`SELECT 1 … LIMIT 1`) must return a row. A coincidence guard catches dense integer keys that contain almost anything: when the key's range covers the candidate's values nearly fully and the names share no token, the join alone does not earn a proposal. Junction tables (two FKs, little else) propose two relations, not a class of their own. **A candidate that fails a gate does not enter the queue at all**; it is recorded in `ontology_agent_reviews` (`kind = 'relation_candidate'`, `outcome = 'declined'`, basis = the failed gate) so the next round does not re-test it against unchanged data.

**5. A re-run supersedes, it does not stack.** Proposals from exploration are keyed by source table and element. When a new round proposes for the same table, the table's older `open` exploration proposals are marked `rejected` with reason `superseded` before the new ones land — one live proposal per element per table. Decided proposals (adopted/rejected by a person) are never touched, and a key a person rejected is not proposed again (the same rule `save_agent_proposals` keeps).

**6. Coverage closes the loop.** The questions report grows a schema-aware slice: which accepted questions still lack classes or properties that the mounted tables could provide, counted from the same unbound signatures and the exploration proposals. Adopting a proposal re-runs the report; a question that stays uncovered after adoption is the next round's priority, not a silent gap.

**7. Not in this record.** No automatic adoption (0012). No query-history mining or term-family detection yet — Auto Ontology's `sql_attribute_suggester` and `term_families` are a later cut, gated on an engine-side `fetch_query_history`. No change to how questions are answered. No PII classification in cut 1; high-cardinality columns are simply never value-sampled.

## What it costs

- One profiling pass per source per run: bounded by `execute`'s 200-row cap per query, so sampling is paged; pure SQL, no model tokens.
- One model call per batch of tables for class/attribute proposals, plus the relation-candidate calls the guards leave open — bounded like alignment's batches, under the existing `acquire_chat` gate.
- Review load: a 100-table warehouse can propose hundreds of elements. The scenario pack (0073) makes "align to an existing class" the common case; the per-table grouping and batch adoption are cut 4.

## Dead ends

- **Creating Metric/Dimension silently** (`ensure_concept_types`): an agent path writing the ontology is exactly what 0012 was written after; a base whose contract grows without a signature cannot be audited.
- **Proposing relations from names alone**: dense integer ids contain almost any integer sample; Auto Ontology measured the false joins and added the coincidence guard. Names propose candidates; rows decide.
- **Putting failed candidates in the queue "flagged"**: a reviewer cannot act on a relation the data already refuted; the queue stays actionable and the refusal stays queryable in the reviews table.

## Cuts

1. Migration `0127`: `column_profiles`, `proposed_by` gains `exploration`, `evidence` column. `schema_profiling` module + `profile_schema` job (postgres, mysql). Exploration proposes entity/attribute types with source, evidence and serves; `ensure_concept_types` retired; supersede rule. A test asserts only adoption writes `entity_types` on this path.
2. Relation verification: declared-FK fast path, containment, join probe, coincidence guard, junction tables; declined candidates recorded, never queued.
3. Metric mappings read the adopted alignments and conventions; a mapping proposal cites its source columns; the wide-table bench does not regress.
4. Schema-aware coverage in the questions report; review workbench groups proposals by source table with evidence and batch adoption.
5. (Deferred) query history → metric suggestions; term families for replicated tables.

## Open questions

- Whether `column_profiles` should expire with the source's schema fingerprint, or refresh only on demand — cut 1 refreshes on demand.
- The containment threshold when samples are partial (200-row cap): cut 2 uses the sampled distinct sets and says so in the evidence; a full-table check is a later refinement.