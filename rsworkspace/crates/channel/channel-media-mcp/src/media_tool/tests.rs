use super::{MediaTool, content};
use crate::opener::tests::{key, opener, ready};
use rmcp::ServiceExt as _;
use rmcp::model::{CallToolRequestParams, ContentBlock, ResourceContents};
use trogon_channel::{ChannelStore, MimeType};
use trogon_nats::jetstream::MockObjectStore;
use trogon_nats::test_support::JetStreamTestServer;

fn mime(raw: &str) -> MimeType {
    MimeType::new(raw).expect("mime")
}

/// A model takes an image or audio as itself and text as text; anything else
/// travels as a blob with its type.
#[test]
fn a_file_is_handed_over_as_the_content_its_type_calls_for() {
    assert!(
        matches!(content("k", &mime("image/png"), b"png".to_vec()), ContentBlock::Image(image) if image.mime_type == "image/png")
    );
    assert!(matches!(
        content("k", &mime("audio/ogg"), b"ogg".to_vec()),
        ContentBlock::Audio(_)
    ));
    let ContentBlock::Resource(text) = content("k", &mime("text/plain"), b"hello".to_vec()) else {
        panic!("text is a resource")
    };
    assert!(
        matches!(&text.resource, ResourceContents::TextResourceContents { text, uri, .. } if text == "hello" && uri == "trogon-media:k")
    );
    let ContentBlock::Resource(pdf) = content("k", &mime("application/pdf"), b"%PDF".to_vec()) else {
        panic!("a document is a resource")
    };
    assert!(matches!(
        &pdf.resource,
        ResourceContents::BlobResourceContents { mime_type: Some(mime), .. } if mime == "application/pdf"
    ));
}

/// Over a real MCP session: the agent lists one tool and opens a photo with
/// it, and a key it was never given comes back as an error result it can read,
/// not a failed call.
#[tokio::test]
async fn an_agent_lists_the_tool_and_opens_a_photo_through_it() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let store = ChannelStore::ensure(&js, "served").await.expect("store");
    let objects = MockObjectStore::new();
    ready(&store, &objects, &key("mybot", "photo"), "image/jpeg", b"jpeg", 4).await;
    let tool = MediaTool {
        opener: opener(store, objects),
    };

    let (server_side, client_side) = tokio::io::duplex(64 * 1024);
    let serving = tokio::spawn(async move { tool.serve(server_side).await.expect("server").waiting().await });
    let client = ().serve(client_side).await.expect("client");

    let tools = client.list_all_tools().await.expect("tools");
    assert_eq!(
        tools.iter().map(|tool| tool.name.as_ref()).collect::<Vec<_>>(),
        ["open_attachment"]
    );

    let call = |media_key: &str| {
        CallToolRequestParams::new("open_attachment").with_arguments(
            serde_json::json!({ "media_key": media_key })
                .as_object()
                .expect("object")
                .clone(),
        )
    };
    let photo =
        serde_json::to_value(client.call_tool(call("telegram.mybot.photo")).await.expect("called")).expect("json");
    assert_eq!(photo["isError"], false);
    assert_eq!(photo["content"][0]["type"], "image");
    assert_eq!(photo["content"][0]["data"], "anBlZw==");

    let foreign =
        serde_json::to_value(client.call_tool(call("telegram.otherbot.photo")).await.expect("called")).expect("json");
    assert_eq!(foreign["isError"], true);
    assert!(
        foreign["content"][0]["text"]
            .as_str()
            .expect("text")
            .contains("not sent to this chat's bot")
    );

    client.cancel().await.expect("close");
    serving.await.expect("server task").expect("server ended");
}
