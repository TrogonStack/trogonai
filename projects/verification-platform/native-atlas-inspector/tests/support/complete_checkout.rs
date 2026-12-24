fn document(kind: &str, name: &str, spec: &str) -> String {
    let api = if kind == "Decision" {
        "decision"
    } else {
        "eventmodel"
    };
    format!(
        "apiVersion: {api}.atlas.trogonstack.com/v1alpha1\nkind: {kind}\nmetadata: {{namespace: checkout, name: {name}, version: 1}}\nspec:\n{spec}\n"
    )
}

fn model(members: &str) -> String {
    document(
        "EventModel",
        "checkout-model",
        &format!("  title: Checkout\n  members: {members}"),
    )
}

pub fn complete_workflow() -> String {
    let members = "[{kind: ENTITY_KIND_COMMAND_SLICE, id: pay}, {kind: ENTITY_KIND_COMMAND, id: pay-order}, {kind: ENTITY_KIND_EVENT, id: payment.requested}, {kind: ENTITY_KIND_SWIMLANE, id: orders}, {kind: ENTITY_KIND_PERSONA, id: buyer}, {kind: ENTITY_KIND_UI, id: checkout-ui}, {kind: ENTITY_KIND_READ_MODEL, id: payments}, {kind: ENTITY_KIND_READ_MODEL_SLICE, id: payment-projection}, {kind: ENTITY_KIND_STORYBOARD, id: checkout-flow}]";
    [
        model(members),
        document("Command", "pay-order", "  title: Pay order\n  swimlane: orders"),
        document("Event", "payment.requested", "  title: Payment requested\n  swimlane: orders"),
        document("Swimlane", "orders", "  title: Orders\n  streamId: orders"),
        document("Persona", "buyer", "  title: Buyer\n  role: customer"),
        document("Ui", "checkout-ui", "  title: Checkout"),
        document("ReadModel", "payments", "  title: Payments\n  sourceEvents: [payment.requested]"),
        document("CommandSlice", "pay", "  title: Pay\n  command: pay-order\n  persona: buyer\n  ui: checkout-ui\n  emittedEvents: [payment.requested]\n  scenarios:\n  - id: paid\n    when: pay-order\n    emit: {events: [payment.requested]}\n  - id: refused\n    when: pay-order\n    reject: {reasonCode: REFUSED, doc: Refuse this request}"),
        document("ReadModelSlice", "payment-projection", "  title: Project payments\n  readModel: payments\n  sourceEvents: [payment.requested]\n  projectionRole: PROJECTION_ROLE_UPSERT\n  scenarios:\n  - id: projected\n    when: [payment.requested]\n    then: payments"),
        document("Storyboard", "checkout-flow", "  title: Checkout flow\n  entry:\n    human: {persona: buyer, ui: checkout-ui}\n    readModel: payments\n  outcome: {events: [payment.requested]}\n  slices: [pay, payment-projection]"),
        document("Decision", "cancelled-payment", "  title: {value: Refuse cancelled payment}\n  status: DECISION_STATUS_ACCEPTED\n  subjects:\n  - connectionId: {value: payment-rule}\n    subject:\n      entity:\n        kind: ENTITY_KIND_COMMAND_SLICE\n        id: {namespace: checkout, slug: pay, version: '1'}\n  options:\n  - optionId: {value: refuse}\n    title: {value: Refuse payment}\n  selectedOption: {value: refuse}\n  rationale: {value: Keep cancellation terminal}"),
    ].join("---\n")
}
