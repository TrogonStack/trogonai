//! Closed-loop load generator for trogon-gateway's Linear webhook route. Each request
//! gets a unique webhookId (so JetStream dedup never short-circuits it), the current
//! webhookTimestamp, and a fresh HMAC signature.
//!
//! Usage: gateway-loadgen <url> <secret> <body_template> <conns> <warmup_secs> <secs> [gateway_pid clk_tck]
//! Prints: rps p50_ms p99_ms total non_2xx gateway_cpu_ms
//! With a pid (Linux), gateway CPU is sampled from /proc exactly at the start and end
//! of the measured window; otherwise gateway_cpu_ms is 0.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use hdrhistogram::Histogram;
use hmac::{Hmac, Mac};
use sha2::Sha256;

#[tokio::main]
async fn main() {
    let a: Vec<String> = std::env::args().collect();
    let (url, secret) = (a[1].clone(), &a[2]);
    let template = std::fs::read_to_string(&a[3]).unwrap();
    let conns: usize = a[4].parse().unwrap();
    let warmup = Duration::from_secs(a[5].parse().unwrap());
    let secs: u64 = a[6].parse().unwrap();
    let gateway = a.get(7).map(|pid| (pid.clone(), a[8].parse::<f64>().unwrap()));
    let cpu_ms = |(pid, hz): &(String, f64)| -> f64 {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap();
        // Fields after the ")" that ends the command name: utime and stime are 12th and 13th.
        let f: Vec<&str> = stat.rsplit_once(')').unwrap().1.split_whitespace().collect();
        (f[11].parse::<f64>().unwrap() + f[12].parse::<f64>().unwrap()) * 1000.0 / hz
    };
    // Same signing as Linear (verified by trogon-gateway's source/linear/signature.rs).
    let key = Hmac::<Sha256>::new_from_slice(secret.as_bytes()).unwrap();

    let client = reqwest::Client::builder().pool_max_idle_per_host(conns).build().unwrap();
    let measuring = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let seq = Arc::new(AtomicU64::new(0));
    let run = std::process::id();

    let tasks: Vec<_> = (0..conns)
        .map(|_| {
            let (client, url, key, template) = (client.clone(), url.clone(), key.clone(), template.clone());
            let (measuring, stop, seq) = (measuring.clone(), stop.clone(), seq.clone());
            tokio::spawn(async move {
                let mut h = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3).unwrap();
                let mut bad = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let n = seq.fetch_add(1, Ordering::Relaxed);
                    let ts = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis();
                    let body = template.replace("__WEBHOOK_ID__", &format!("wh-{run}-{n}")).replace("__TS__", &ts.to_string());
                    let mut mac = key.clone();
                    mac.update(body.as_bytes());
                    let sig = hex::encode(mac.finalize().into_bytes());
                    let t = Instant::now();
                    let ok = match client.post(&url).header("content-type", "application/json").header("linear-signature", sig).body(body).send().await {
                        // Drain the body so the connection goes back to the pool.
                        Ok(r) => r.status().is_success() & r.bytes().await.is_ok(),
                        Err(_) => false,
                    };
                    if measuring.load(Ordering::Relaxed) {
                        h.saturating_record(t.elapsed().as_micros().max(1) as u64);
                        bad += u64::from(!ok);
                    }
                }
                (h, bad)
            })
        })
        .collect();

    tokio::time::sleep(warmup).await;
    let cpu0 = gateway.as_ref().map_or(0.0, cpu_ms);
    measuring.store(true, Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(secs)).await;
    measuring.store(false, Ordering::Relaxed);
    let cpu1 = gateway.as_ref().map_or(0.0, cpu_ms);
    stop.store(true, Ordering::Relaxed);

    let mut all = Histogram::<u64>::new_with_bounds(1, 60_000_000, 3).unwrap();
    let mut bad = 0;
    for t in tasks {
        let (h, b) = t.await.unwrap();
        all.add(&h).unwrap();
        bad += b;
    }
    println!(
        "{:.1}\t{:.2}\t{:.2}\t{}\t{}\t{:.0}",
        all.len() as f64 / secs as f64,
        all.value_at_quantile(0.5) as f64 / 1000.0,
        all.value_at_quantile(0.99) as f64 / 1000.0,
        all.len(),
        bad,
        cpu1 - cpu0
    );
}
