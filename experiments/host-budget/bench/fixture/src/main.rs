fn main() {
    let _ = regex::Regex::new("x").unwrap();
    let _ = reqwest::Client::new();
    println!("{}", serde_json::json!({ "ok": true }));
}
