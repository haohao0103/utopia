-- PG 的 `ON DELETE RESTRICT` / `NO ACTION` 是「语句结束后」才校验的 AFTER ROW 触发器：
-- 一条 `DELETE FROM organizations` 级联掉整棵子树后，引用行早已随之消失，语句照常成功。
-- OB（MySQL 模式）的 RESTRICT 是逐行即时校验：级联删父行时若引用行还没轮到，
-- 就报 1451 "Cannot delete or update a parent row"。实测 `entities_type_same_kb`
-- 会挡住任何带实体的库被删（`DELETE FROM organizations` / `DELETE FROM knowledge_bases`
-- 一律失败），55 个测试的 teardown 死在这里。
--
-- 引用方与被引用方都在 organizations 的级联链里（子行本来就随子树一起消失），
-- 这里把这 21 条外键改成 `ON DELETE CASCADE`：整棵子树删除的最终状态与 PG 一致。
-- 代价是单行删除不再报错而是连带删除——本仓没有依赖「删父行必须失败」的调用方
-- （`ontology::delete_entity_type` 只在类型没有实体时被调用）。

ALTER TABLE `agent_decisions` DROP FOREIGN KEY `agent_decisions_decided_by_fkey`;
ALTER TABLE `agent_decisions` ADD CONSTRAINT `agent_decisions_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `axiom_violations` DROP FOREIGN KEY `axiom_violations_decided_by_fkey`;
ALTER TABLE `axiom_violations` ADD CONSTRAINT `axiom_violations_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `concept_mapping_revisions` DROP FOREIGN KEY `concept_mapping_revisions_changed_by_fkey`;
ALTER TABLE `concept_mapping_revisions` ADD CONSTRAINT `concept_mapping_revisions_changed_by_fkey` FOREIGN KEY (`changed_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `concept_mappings` DROP FOREIGN KEY `concept_mappings_decided_by_fkey`;
ALTER TABLE `concept_mappings` ADD CONSTRAINT `concept_mappings_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `concept_mappings` DROP FOREIGN KEY `concept_mappings_written_by_fkey`;
ALTER TABLE `concept_mappings` ADD CONSTRAINT `concept_mappings_written_by_fkey` FOREIGN KEY (`written_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `data_source_grants` DROP FOREIGN KEY `data_source_grants_granted_by_fkey`;
ALTER TABLE `data_source_grants` ADD CONSTRAINT `data_source_grants_granted_by_fkey` FOREIGN KEY (`granted_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `derived_facts` DROP FOREIGN KEY `derived_facts_rule_same_kb`;
ALTER TABLE `derived_facts` ADD CONSTRAINT `derived_facts_rule_same_kb` FOREIGN KEY (`kb_id`, `rule_id`) REFERENCES `rules` (`kb_id`, `id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `document_deletions` DROP FOREIGN KEY `document_deletions_deleted_by_fkey`;
ALTER TABLE `document_deletions` ADD CONSTRAINT `document_deletions_deleted_by_fkey` FOREIGN KEY (`deleted_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `entities` DROP FOREIGN KEY `entities_merged_into_fkey`;
ALTER TABLE `entities` ADD CONSTRAINT `entities_merged_into_fkey` FOREIGN KEY (`merged_into`) REFERENCES `entities` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `entities` DROP FOREIGN KEY `entities_type_same_kb`;
ALTER TABLE `entities` ADD CONSTRAINT `entities_type_same_kb` FOREIGN KEY (`kb_id`, `type_id`) REFERENCES `entity_types` (`kb_id`, `id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `entity_merges` DROP FOREIGN KEY `entity_merges_target_type_before_fkey`;
ALTER TABLE `entity_merges` ADD CONSTRAINT `entity_merges_target_type_before_fkey` FOREIGN KEY (`target_type_before`) REFERENCES `entity_types` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `entity_merges` DROP FOREIGN KEY `entity_merges_merged_by_fkey`;
ALTER TABLE `entity_merges` ADD CONSTRAINT `entity_merges_merged_by_fkey` FOREIGN KEY (`merged_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `entity_retypes` DROP FOREIGN KEY `entity_retypes_actor_id_fkey`;
ALTER TABLE `entity_retypes` ADD CONSTRAINT `entity_retypes_actor_id_fkey` FOREIGN KEY (`actor_id`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `facts` DROP FOREIGN KEY `facts_supersedes_same_kb`;
ALTER TABLE `facts` ADD CONSTRAINT `facts_supersedes_same_kb` FOREIGN KEY (`supersedes`) REFERENCES `facts` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `ontology_defects` DROP FOREIGN KEY `ontology_defects_decided_by_fkey`;
ALTER TABLE `ontology_defects` ADD CONSTRAINT `ontology_defects_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `ontology_proposals` DROP FOREIGN KEY `ontology_proposals_decided_by_fkey`;
ALTER TABLE `ontology_proposals` ADD CONSTRAINT `ontology_proposals_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `pending_facts` DROP FOREIGN KEY `pending_facts_proposed_by_fkey`;
ALTER TABLE `pending_facts` ADD CONSTRAINT `pending_facts_proposed_by_fkey` FOREIGN KEY (`proposed_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `rejected_facts` DROP FOREIGN KEY `rejected_facts_rejected_by_fkey`;
ALTER TABLE `rejected_facts` ADD CONSTRAINT `rejected_facts_rejected_by_fkey` FOREIGN KEY (`rejected_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `resolution_reviews` DROP FOREIGN KEY `resolution_reviews_decided_by_fkey`;
ALTER TABLE `resolution_reviews` ADD CONSTRAINT `resolution_reviews_decided_by_fkey` FOREIGN KEY (`decided_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `type_refinement_pairs` DROP FOREIGN KEY `type_refinement_pairs_approved_by_fkey`;
ALTER TABLE `type_refinement_pairs` ADD CONSTRAINT `type_refinement_pairs_approved_by_fkey` FOREIGN KEY (`approved_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
ALTER TABLE `users` DROP FOREIGN KEY `users_deactivated_by_fkey`;
ALTER TABLE `users` ADD CONSTRAINT `users_deactivated_by_fkey` FOREIGN KEY (`deactivated_by`) REFERENCES `users` (`id`) ON DELETE CASCADE ON UPDATE RESTRICT;
