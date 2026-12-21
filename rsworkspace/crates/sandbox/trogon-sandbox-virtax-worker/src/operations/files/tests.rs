use serde_json::{Value, json};
use trogon_sandbox_contract::{FileOpErrorKind, FileOpResponse};

use super::Guest;
use crate::operations::fake_vx;

impl Guest<'_> {
    async fn call(&self, verb: &str, fields: Value) -> anyhow::Result<Value> {
        let mut body = fields;
        body["lease_id"] = "lease".into();
        let bytes = self.serve(verb, &serde_json::to_vec(&body)?).await?;
        Ok(serde_json::from_slice(&bytes)?)
    }

    async fn op(&self, fields: Value) -> anyhow::Result<Value> {
        self.call("file_op", json!({"op":fields})).await
    }
}

#[tokio::test]
async fn reads_binary_ranges_and_reports_eof_and_truncation() -> anyhow::Result<()> {
    let (_directory, api) = fake_vx(
        r#"
case "$*" in
    'machine fs read --json --offset 1 --length 2 -- mch_a --output') size=4 ;;
    'machine fs read --json --offset 0 --length 16777216 -- mch_a raw') size=2 ;;
    'machine fs read --json --offset 0 --length 16777216 -- mch_a missing') exit 3 ;;
    *) exit 2 ;;
esac
printf '{"entry":{"size":%s}}\n' "$size"
echo '{"bytes":"AA=="}'
echo '{"bytes":"/w=="}'
echo '{"end":{"sent":2}}'
"#,
    )?;
    let guest = Guest {
        api: &api,
        machine: "mch_a",
    };
    let reply = guest
        .op(json!({"op":"read","path":"--output","offset":1,"max_bytes":2}))
        .await?;
    assert_eq!(
        reply,
        json!({"outcome":"content","data":"AP8=","offset":1,"total_size":4,"eof":false,"truncated":true})
    );
    let raw = guest.call("read_file", json!({"path":"raw"})).await?;
    assert_eq!(raw, json!({"outcome":"content","data":[0,255]}));
    let missing = guest.call("read_file", json!({"path":"missing"})).await?;
    assert_eq!(missing, json!({"outcome":"not_found"}));
    let hash = guest.op(json!({"op":"checksum","path":"raw"})).await?;
    assert_eq!(hash["bytes"], 2);
    assert_eq!(
        hash["sha256"],
        "06eb7d6a69ee19e5fbdf749018d3d2abfa04bcbd1365db312eb86dc7169389b8"
    );
    Ok(())
}

#[tokio::test]
async fn read_rejects_cut_short_or_contradictory_streams() -> anyhow::Result<()> {
    for script in [
        r#"echo '{"entry":{"size":1}}'"#,
        r#"echo '{"entry":{"size":2}} {"bytes":"AA=="} {"end":{"sent":1}}'"#,
        r#"echo '{"entry":{"size":0}} {"end":{"sent":0}} {"bytes":"AA=="}'"#,
        r#"echo '{"entry":{"size":1}} {"bytes":"?"} {"end":{"sent":1}}'"#,
    ] {
        let (_directory, api) = fake_vx(script)?;
        let guest = Guest {
            api: &api,
            machine: "mch_a",
        };
        assert!(matches!(
            guest.read("file", 0, None, None).await,
            Err(FileOpResponse::Failed {
                kind: FileOpErrorKind::Io,
                ..
            })
        ));
    }
    Ok(())
}

#[tokio::test]
async fn writes_binary_stdin_with_octal_mode_and_no_host_path_flags() -> anyhow::Result<()> {
    let (directory, api) = fake_vx(
        r#"
test "$*" = 'machine fs write --json --mode 640 -- mch_a --input'
/bin/cat > "$0.bytes"
echo '{"name":"eA==","type":"file","mode":416,"size":2}'
"#,
    )?;
    let guest = Guest {
        api: &api,
        machine: "mch_a",
    };
    let reply = guest
        .op(json!({"op":"write","path":"--input","data":"AP8=","mode":416,"truncate":true}))
        .await?;
    assert_eq!(reply, json!({"outcome":"written","bytes":2,"size":2}));
    assert_eq!(std::fs::read(directory.path().join("vx.bytes"))?, [0, 255]);
    let reply = guest
        .call(
            "write_files",
            json!({"files":[{"path":"--input","mode":416,"content":[255,0]}]}),
        )
        .await?;
    assert_eq!(reply, json!({"outcome":"written"}));
    assert_eq!(std::fs::read(directory.path().join("vx.bytes"))?, [255, 0]);
    Ok(())
}

#[tokio::test]
async fn unsupported_options_never_reach_the_guest() -> anyhow::Result<()> {
    let (directory, api) = fake_vx("echo unexpected > \"$0.called\"")?;
    let guest = Guest {
        api: &api,
        machine: "mch_a",
    };
    for request in [
        json!({"op":{"op":"read","path":"a"},"as_user":"alice"}),
        json!({"op":{"op":"write","path":"a","data":"AA==","offset":1,"truncate":true}}),
        json!({"op":{"op":"write","path":"a","data":"AA==","truncate":false}}),
        json!({"op":{"op":"write","path":"a","data":"AA==","truncate":true,"create_parents":false}}),
        json!({"op":{"op":"mkdir","path":"a","parents":false}}),
    ] {
        assert_eq!(guest.call("file_op", request).await?["outcome"], "unsupported");
    }
    assert_eq!(
        guest.call("read_file", json!({"as_user":"alice","path":"a"})).await?["outcome"],
        "denied"
    );
    assert_eq!(
        guest.call("write_files", json!({"as_user":"alice","files":[]})).await?["outcome"],
        "denied"
    );
    assert!(!directory.path().join("vx.called").exists());
    Ok(())
}

#[tokio::test]
async fn recursive_listing_decodes_metadata_and_skips_symlink_targets() -> anyhow::Result<()> {
    let (_directory, api) = fake_vx(
        r#"
case "$*" in
    'machine fs list --json -- mch_a /')
        echo '{"entries":[{"name":"ZA==","type":"directory","mode":493,"size":0},{"name":"bA==","type":"symlink","mode":511,"size":1,"symlink":"ZA=="}]}' ;;
    'machine fs list --json -- mch_a /d')
        echo '{"entries":[{"name":"Zg==","type":"file","mode":420,"size":2,"modified":"1970-01-01T00:00:01.234Z"}]}' ;;
    *) exit 2 ;;
esac
"#,
    )?;
    let guest = Guest {
        api: &api,
        machine: "mch_a",
    };
    let reply = guest.op(json!({"op":"list","path":"/","recursive":true})).await?;
    assert_eq!(reply["entries"][1]["symlink_target"], "d");
    assert_eq!(reply["entries"][2]["path"], "d/f");
    assert_eq!(reply["entries"][2]["modified_unix_ms"], 1234);
    assert_eq!(reply["truncated"], false);
    let limited = guest
        .op(json!({"op":"list","path":"/","recursive":true,"max_entries":1}))
        .await?;
    assert_eq!(limited["truncated"], true);
    assert_eq!(limited["entries"].as_array().map(Vec::len), Some(1));
    Ok(())
}

#[tokio::test]
async fn mkdir_rename_and_remove_preserve_existence_and_overwrite_flags() -> anyhow::Result<()> {
    let (_directory, api) = fake_vx(
        r#"
case "$*" in
    'machine fs stat --json -- mch_a d'|'machine fs remove --json -- mch_a missing') exit 3 ;;
    'machine fs mkdir --json -- mch_a d'|'machine fs stat --json -- mch_a e')
        echo '{"name":"ZA==","type":"directory","mode":493,"size":0}' ;;
    'machine fs rename --json --keep -- mch_a d --input')
        echo '{"name":"Zg==","type":"directory","mode":493,"size":0}' ;;
    'machine fs rename --json -- mch_a d e')
        echo '{"name":"ZQ==","type":"directory","mode":493,"size":0}' ;;
    'machine fs remove --json --recursive -- mch_a d') echo '{"removed":"ZA=="}' ;;
    *) exit 2 ;;
esac
"#,
    )?;
    let guest = Guest {
        api: &api,
        machine: "mch_a",
    };
    assert_eq!(
        guest.op(json!({"op":"mkdir","path":"d"})).await?["already_existed"],
        false
    );
    assert_eq!(
        guest.op(json!({"op":"mkdir","path":"e"})).await?["already_existed"],
        true
    );
    assert_eq!(
        guest.op(json!({"op":"rename","from":"d","to":"--input"})).await?["outcome"],
        "renamed"
    );
    assert_eq!(
        guest
            .op(json!({"op":"rename","from":"d","to":"e","overwrite":true}))
            .await?["outcome"],
        "renamed"
    );
    assert_eq!(
        guest.op(json!({"op":"remove","path":"d","recursive":true})).await?["existed"],
        true
    );
    assert_eq!(
        guest.op(json!({"op":"remove","path":"missing"})).await?["existed"],
        false
    );
    Ok(())
}
