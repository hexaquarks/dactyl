use crate::conversation_storage::CompletedTurn;
use crate::paper::PaperId;

use super::Assistant;

impl Assistant {
    /// The paper's validated transcript, including any restored turns.
    pub fn finalized_turns(&self, paper_id: &PaperId) -> &[CompletedTurn] {
        self.conversations
            .get(paper_id)
            .map_or(&[], |conversation| conversation.turns.as_slice())
    }

    pub(crate) fn restore_chat(&mut self, id: &PaperId, mut turns: Vec<CompletedTurn>) {
        if turns.is_empty() {
            return;
        }

        let conversation = self.conversations.entry(id.clone()).or_default();
        let shared_prefix = conversation
            .turns
            .iter()
            .zip(&turns)
            .take_while(|(local, saved)| local == saved)
            .count();

        if shared_prefix == turns.len() {
            return;
        }

        if self.active_paper.as_ref() == Some(id) {
            self.citations.take();
        }

        let restored_count = turns.len();
        turns.extend(conversation.turns.drain(shared_prefix..));
        conversation.turns = turns;

        // The file has no provider account identity. Only the local suffix can remain in prompts.
        let excluded_local_turns = conversation.history_start.saturating_sub(shared_prefix);
        conversation.history_start = restored_count + excluded_local_turns;
    }

    pub(crate) fn has_unsaved_conversations(
        &self,
        persisted_turns: impl Fn(&PaperId) -> usize,
    ) -> bool {
        self.is_pending()
            || self.conversations.iter().any(|(id, conversation)| {
                !conversation.draft.is_empty() || conversation.turns.len() > persisted_turns(id)
            })
    }
}
