wit_bindgen::generate!({
    path: "../../wit",
    world: "worker",
    generate_all,
});

use durable::nats::workflow::{http, next_provider_key, HttpError};

struct Inventory;

const UNKNOWN: i64 = -1;
const DENIED: i64 = -2;
const PROVIDER: &str = "https://inventory.example.test/reservations";

impl Guest for Inventory {
    fn run(quantity: i64) -> i64 {
        if quantity <= 0 {
            return DENIED;
        }
        let key = next_provider_key();
        let request = format!("{key}:{quantity}");
        match http("POST", PROVIDER, request.as_bytes()) {
            Ok(receipt) if receipt.status == 201 && receipt.body == request.as_bytes() => {
                return quantity;
            }
            Err(HttpError::Denied(_)) => return DENIED,
            Ok(_)
            | Err(
                HttpError::Transport(_) | HttpError::Interrupted(_) | HttpError::ResponseTooLarge,
            ) => {}
        }

        // The provider may already have committed. Only retry the read-only lookup.
        let lookup = format!("{PROVIDER}/{key}");
        let mut result = http("GET", &lookup, &[]);
        if matches!(result, Err(HttpError::Transport(_))) {
            result = http("GET", &lookup, &[]);
        }
        match result {
            Ok(receipt) if receipt.status == 200 && receipt.body == request.as_bytes() => quantity,
            _ => UNKNOWN,
        }
    }
}

export!(Inventory);
