use super::*;

#[test]
fn recovery_conversation_prompts_match_the_contract_literals() {
    assert_eq!(
        recovery_conversation_prompt(RecoveryConversationKind::ContinueResponse),
        CONTINUE_RESPONSE
    );
    assert_eq!(
        recovery_conversation_prompt(RecoveryConversationKind::RegenerateTool),
        REGENERATE_TOOL
    );
    assert_eq!(
        recovery_conversation_prompt(RecoveryConversationKind::ContinueAfterConfirmedTool),
        CONTINUE_AFTER_CONFIRMED_TOOL
    );
    assert_eq!(
        recovery_conversation_prompt(RecoveryConversationKind::ReconcileTool),
        RECONCILE_TOOL
    );
}
