use super::*;

#[tokio::test]
async fn generic_source_access_uses_retained_opaque_origin_instead_of_a_prefix_guess() -> anyhow::Result<()> {
    let fixture = Fixture::start().await?;
    fixture
        .http
        .post(format!("{}/watchers", fixture.mount))
        .bearer_auth(fixture.auth.0.machine_credential())
        .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"opaque-provider"}]}))
        .send()
        .await?
        .error_for_status()?;
    let source = format!("{KEY}:room: literal * /opaque");
    let external_thread = format!("{KEY}:unrelated/thread-42");
    fixture.bind(&source).await?;
    let imported=fixture.http.post(format!("{}/sync/imports",fixture.mount)).bearer_auth(fixture.auth.0.machine_credential())
        .json(&json!({"op":"post","from":KEY,"channel":CHANNEL,"id":"opaque-source-read",
            "text":"Opaque provider root","author":{"id":format!("{KEY}:user:alice"),"handle":"alice","name":"Alice","avatar":null,"isBot":false},
            "labels":{},"origin":{"channel":source,"thread":external_thread,"message":"external/root","subthread":null,"context":null}}))
        .send().await?;
    assert_eq!(imported.status(), StatusCode::OK);
    let response = fixture.access(&external_thread).send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proof: Value = response.json().await?;
    assert_eq!(proof["source"], source);
    assert_eq!(proof["target"], external_thread);
    assert_eq!(proof["channel"], CHANNEL);
    assert_eq!(
        fixture
            .access(&format!("{source}:unmapped-thread"))
            .send()
            .await?
            .status(),
        StatusCode::FORBIDDEN
    );
    fixture.opt_in(false).await?;
    assert_eq!(
        fixture.access(&external_thread).send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}

#[tokio::test]
async fn opaque_source_permalink_access_uses_exact_message_claims_and_retains_tombstone_authority() -> anyhow::Result<()>
{
    let fixture = Fixture::start().await?;
    let token = fixture.auth.0.machine_credential();
    fixture
        .http
        .post(format!("{}/watchers", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"watch":{},"sync":[{"key":KEY,"platform":"opaque-provider"}]}))
        .send()
        .await?
        .error_for_status()?;
    let source = format!("{KEY}:literal source *");
    let group = format!("{KEY}:unrelated-group");
    let nested = format!("{group}:nested");
    fixture.bind(&source).await?;
    let author = json!({"id":format!("{KEY}:user:alice"),"handle":"alice","name":"Alice","avatar":null,"isBot":false});
    fixture.http.post(format!("{}/sync/imports",fixture.mount)).bearer_auth(&token).json(&json!({"op":"post","from":KEY,"channel":CHANNEL,"id":"opaque-subthread-read","text":"Subthread source","author":author,"labels":{},"origin":{"channel":source,"thread":group,"message":"external/root","subthread":nested,"context":null}})).send().await?.error_for_status()?;
    let request = |thread: &str, message: &str| {
        fixture
            .access_as(&fixture.auth.0.owner, &token, KEY, thread)
            .json(&json!({"target":thread,"message":message}))
    };
    let response = request(&nested, "external/root").send().await?;
    assert_eq!(response.status(), StatusCode::OK);
    let proof: Value = response.json().await?;
    assert_eq!(proof["source"], source);
    assert_eq!(proof["target"], nested);
    assert_eq!(proof["message"], "external/root");
    assert_eq!(
        request(&nested, "unknown-message").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    fixture
        .http
        .post(format!("{}/sync/imports", fixture.mount))
        .bearer_auth(&token)
        .json(&json!({"op":"delete","from":KEY,"origin":{"thread":nested,"message":"external/root"},"author":author}))
        .send()
        .await?
        .error_for_status()?;
    for thread in [&nested, &group] {
        assert_eq!(request(thread, "external/root").send().await?.status(), StatusCode::OK);
    }
    fixture.opt_in(false).await?;
    assert_eq!(
        request(&nested, "external/root").send().await?.status(),
        StatusCode::FORBIDDEN
    );
    Ok(())
}
