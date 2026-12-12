use croner::Cron;

/// Parses a 5-field (standard) or 6-field (with seconds) cron expression.
/// 5-field: minute hour dom month dow
/// 6-field: second minute hour dom month dow
pub fn parse_cron(spec: &str) -> Result<Cron, croner::errors::CronError> {
    let fields: Vec<&str> = spec.split_whitespace().collect();
    match fields.len() {
        5 => Cron::new(spec).parse(),
        6 => Cron::new(spec).with_seconds_required().parse(),
        _ => Err(croner::errors::CronError::InvalidPattern(format!(
            "invalid cron expression: expected 5 or 6 fields, got {}",
            fields.len()
        ))),
    }
}

/// Converts a 5-field standard cron expression to the 6-field form required
/// by the NATS server scheduler (which uses seconds as the first field).
/// 6-field expressions are passed through unchanged.
pub fn nats_cron(expr: &str) -> String {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() == 5 {
        format!("0 {}", expr)
    } else {
        expr.to_owned()
    }
}
