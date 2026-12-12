//! A small provider ledger showing stable keys and interrupted-effect
//! reconciliation.
//!
//! Run with:
//!
//!   cargo run --example provider_ledger

use durable_nats_sdk::ProviderKey;

#[derive(Clone, Debug, PartialEq, Eq)]
struct Receipt {
    id: String,
    reference: String,
    amount: u64,
}

#[derive(Default)]
struct ProviderLedger {
    attempts: usize,
    receipts: Vec<Receipt>,
}

impl ProviderLedger {
    fn charge(&mut self, key: &ProviderKey, amount: u64, honor_key: bool) -> Receipt {
        self.attempts += 1;
        if honor_key {
            if let Some(receipt) = self
                .receipts
                .iter()
                .find(|receipt| receipt.reference == key.as_str())
            {
                return receipt.clone();
            }
        }

        let receipt = Receipt {
            id: format!("receipt-{}", self.receipts.len() + 1),
            reference: key.as_str().to_owned(),
            amount,
        };
        self.receipts.push(receipt.clone());
        receipt
    }

    fn receipt(&self, reference: &str) -> Option<&Receipt> {
        self.receipts
            .iter()
            .find(|receipt| receipt.reference == reference)
    }
}

fn main() {
    // Inside a registered child, obtain this with `ctx.provider_key()`.
    let key = ProviderKey::from_parts("orders", "order-42", "order-42/0");
    let mut keyed = ProviderLedger::default();

    let accepted = keyed.charge(&key, 1_200, true);
    println!("provider accepted {} with key {}", accepted.id, key);

    // The worker was lost after provider acceptance but before the child was
    // settled locally. A replacement derives the same key from the same
    // origin, run, and executing step.
    let replacement_key = ProviderKey::from_parts("orders", "order-42", "order-42/0");
    assert_eq!(key, replacement_key);
    let replayed = keyed.charge(&replacement_key, 1_200, true);
    assert_eq!(accepted, replayed);
    assert_eq!(keyed.receipts.len(), 1);
    println!(
        "replacement reused the key; {} charge attempt(s), {} receipt(s)",
        keyed.attempts,
        keyed.receipts.len()
    );

    // A provider can support receipt lookup without supporting idempotency
    // keys. Keep the effect non-idempotent so the SDK reports Interrupted
    // rather than running it again.
    let mut receipt_only = ProviderLedger::default();
    let key = ProviderKey::from_parts("orders", "order-43", "order-43/0");
    let accepted = receipt_only.charge(&key, 900, false);

    // The parent catches ClientError::Interrupted { child_id } and derives the
    // reconciliation key with ctx.provider_key_for_step(child_id).
    let reconciliation_key = ProviderKey::from_parts("orders", "order-43", "order-43/0");
    let receipt = receipt_only
        .receipt(reconciliation_key.as_str())
        .expect("accepted charge must have a receipt");
    assert_eq!(receipt, &accepted);
    assert_eq!(receipt_only.attempts, 1);
    println!(
        "reconciled {} before any retry; {} charge attempt(s)",
        receipt.id, receipt_only.attempts
    );
}
