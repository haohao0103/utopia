# 0076 · Knowledge operations wrap the ontology, they do not replace it

- **Status**: Implemented · 2026-12-22 · migrations 0151–0156 · open: none
- **Written**: 2026-12-22 (conventions in the [README](README.md))
- **Related**: [0012](0012-the-ontology-is-a-contract-not-a-suggestion.md) (the ontology is a contract, people adopt it); [0014](0014-identity-from-the-person-scope-from-the-token.md) (identity from the person, scope from the token); [0015](0015-recording-a-sentence-is-not-asserting-a-fact.md) (proposals wait for a nod); [0043](0043-every-review-queue-is-governed.md) (every review queue is governed); [0046](0046-the-app-surface-is-mcp.md) (the app surface is MCP); [0048](0048-provenance-references-stay-inside-the-knowledge-base.md) (evidence stays inside the KB); [0061](0061-the-ontology-is-proposed-from-the-open-graph-and-judged-by-its-questions.md) (proposals and competency questions); [0077](../plan/0077-借鉴Unity知识运营层与Agent接口补强计划.md) (the plan this record precedes)

## Problem

Utopia's semantic core — the two-clock ledger, the governance engine, and the
three layers of open graph, ontology and typed facts — is already deeper than what
Unity Ontology offers. What it lacks is the layer around that core:

- external knowledge such as glossaries, metric definitions and wiki exports has
  to be ingested by hand and has no lightweight sync contract;
- business definitions, background, examples and competency questions have no
  place of their own beside the ontology elements;
- tables, schemas and ontology elements have no business-domain grouping for
  filtering, navigation or scoped review;
- an agent working over MCP can search documents and the graph but cannot read
  the ontology, submit structured feedback or draft a page, so every gap has to
  be relayed by a person.

Unity Ontology fills these gaps with Snippets, Ontology Pages, Domains and an
agent-facing tool surface. We borrow those shapes. We do not borrow a second
semantic model, a second search path, a second permission system or a second
review queue.

## Decisions

### 1. Keep the core, borrow the outer layer

The dual-time ledger, fact / statement / evidence chain, open-graph extraction,
two-vote alignment, typed facts, ontology consistency checks and RDF/OWL import
and export are untouched. Snippets and Ontology Pages are materialized as
ordinary `documents` rows and go through the existing chunking, embedding and
retrieval path; no separate vector index is built. The governance engine,
precedents, impact gates, second-eye review and `adopt()` entry point remain the
only path by which ontology elements and published pages change.

### 2. Three new red lines, all following 0012 and 0043

- An agent may write only proposals, missing-type records and `draft` pages. It
  never writes `entity_types`, `relation_types`, `attribute_types`, `entities`
  or a published page.
- Publishing a page, accepting a proposal and settling feedback are people's
  actions, performed by a person with the appropriate role. An agent cannot
  approve its own input.
- Every feedback item carries evidence — document, chunk, snippet or page
  references — and a reference outside the knowledge base is rejected (0048).

### 3. Domain is a grouping inside a KB, not a permission boundary

`ontology_domains` groups tables, schemas, ontology elements, snippets and pages
inside one knowledge base. Membership roles are `viewer` and `curator`; a
curator gains domain-scoped approval (publishing that domain's pages, reviewing
that domain's proposals) on top of whatever the KB role already allows. They do
not gain cross-domain read access and they do not bypass the KB role check. The
KB / workspace role guard always runs first (0014). KB admins and owners can
manage every domain. Archived domains are soft-deleted and stop matching new
objects; existing membership remains readable.

### 4. Snippets reuse source identity and fail safe on bulk deletion

A snippet is a source artifact: `SourceKind::Snippets` joins the existing source
framework, each snippet keeps an `external_key` and is materialized as one
`documents` row. Deletion follows the existing `missing_since` tombstone and
`source_sync_runs` audit; nothing is hard-deleted. Before applying, a sync
produces a diff preview. If the number of tombstones would exceed 75% of the
live snippets (`delete_ratio_threshold`, overridable per source config), the run
is recorded as `refused`, no document changes, and only an explicit
`acknowledge_bulk_delete` from an editor or above — audited first — lets the
run proceed.

### 5. Ontology Pages have two states and cannot skip review

A page is `draft` or `published`. Drafts can be created and edited by editors;
an agent with write scope can create or update drafts it created. Publishing,
unpublishing and soft deletion are reserved for the domain curator or a KB
admin / owner and are written to the audit ledger. Editing a published page puts
it back into `draft` while the previously published content stays visible to
retrieval until the new draft is published. Pages are materialized into the
existing document / chunk retrieval path and linked to ontology elements,
competency questions and snippets through `ontology_page_links`.

### 6. Agent access is MCP tools over the same implementation as chat

The ontology tools are added to the existing `tools.rs` dispatch, the existing
`chat.rs` tool definitions and the existing `mcp.rs` `EXPOSED` / `WRITABLE`
allow-lists. Three read tools (`search_ontology`, `get_ontology_page`,
`list_competency_questions`) and two write tools (`submit_ontology_feedback`,
`create_ontology_page_draft`) follow the existing double authorization: token
scope is the ceiling, KB role is the permission, and write tools are open only
when `can_write` holds (0014, 0046). Feedback lands in the existing
`ontology_misses`, `ontology_proposals` and `competency_questions` queues; no
new review queue is created.

### 7. Migration order depends on 0076's plan and is not rewritten

The plan reserves migrations 0151 (domains), 0152 (snippets), 0153 (pages) and
0154 (MCP feedback columns) after the current maximum 0150. Published migration
files are never edited. If the ontology auto-build plan (0076 plan) has not
landed its `proposed_by = 'exploration'` value by the time 0154 runs, the CHECK
constraint is rebuilt from the values actually present, adding only `mcp_agent`.

*Revision 2026-12-22 (the implementing cuts):* the four reserved numbers were used as planned and
two more followed. 0155 converts the tables of 0151–0153 from `utf8mb4_bin` to the business collation
`utf8mb4_0900_as_cs`, because OceanBase reports the binary-collated string columns as `VARBINARY`
over the binary protocol and sqlx then fails to read a `String` (0129, 0136). 0156 adds
`ontology_domain_objects`, which carries the domain and the tags of a table, a schema and an ontology
element: those main tables get no `domain_id` column, since `graph.rs` maps them with `SELECT t.*`,
while `snippets` and `ontology_pages` keep their own `domain_id`.

## Dead ends

- **A second vector index for snippets or pages.** The chunks, embeddings and
  citations are already shared by every document; a parallel index would double
  the write path and split relevance ranking.
- **Letting an agent publish a page or write an ontology element directly.**
  That is the failure mode 0012 was written against, and MCP gives the model no
  more authority than a person typing the same request.
- **Using a Domain as a read permission boundary.** Roles already live on the
  knowledge base and workspace (0014); adding a second boundary would make two
  different answers to "may this token read this row" possible.
- **A separate feedback queue for MCP.** The proposals, misses and questions
  already carry precedents, impact gates and second-eye review; a fourth queue
  would escape all of them.
- **Hard-deleting snippets when an entry disappears from the feed.** A feed
  export error would erase knowledge; the tombstone already exists in the source
  framework and restores on the next successful sync.

## Status history

The status line as it stood on 2026-12-22, while the cuts of [0077](../plan/0077-借鉴Unity知识运营层与Agent接口补强计划.md)
were still open:

> In progress · 2026-12-22 · migrations 0151–0154 · open: Snippets, Domains, Ontology Pages, ontology MCP tools
