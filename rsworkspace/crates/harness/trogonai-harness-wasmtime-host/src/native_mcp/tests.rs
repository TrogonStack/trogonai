use std::time::Duration;

use serde_json::json;
use trogonai_harness_wasmtime_host::mcp_broker::SelectionId;
use trogonai_harness_wasmtime_host::mcp_events::{OperationIdentity, RequestIdentity, ServerIdentity};

use super::*;

#[test]
fn a_grant_requires_an_absolute_executable_and_resolved_environment_bindings() {
    let file = tempfile::NamedTempFile::new().unwrap();
    for config in [
        json!({"name":"fixture","program":"python3"}),
        json!({"name":"fixture","program":"/usr/bin/python3","pass_env":["TROGONAI_MCP_INTENTIONALLY_UNSET"]}),
        json!({"name":"fixture","program":"/usr/bin/python3","inherit":true}),
    ] {
        std::fs::write(file.path(), config.to_string()).unwrap();
        assert!(read_grant(file.path()).is_err());
    }
}

const SERVER: &str = r#"
import json, os, sys
assert 'HOME' not in os.environ
def emit(fields):
    print(json.dumps(dict(jsonrpc='2.0', **fields)), flush=True)
def changed():
    emit({'method':'notifications/tools/list_changed'})
ready = False
for line in sys.stdin:
    message = json.loads(line)
    method = message['method']
    if method == 'initialize':
        assert message['params']['capabilities'] == {}
        assert message['params']['clientInfo']['name'] == 'trogonai'
        result = {'protocolVersion':message['params']['protocolVersion'],
                  'capabilities':{'tools':{'listChanged':True}},
                  'serverInfo':{'name':'fixture', 'version':'1'}}
    elif method == 'notifications/initialized':
        ready = True
        continue
    elif method == 'tools/list':
        assert ready
        if message['params'] == {}:
            emit({'id':message['id'],'result':{'tools':[], 'nextCursor':'remaining'}})
            continue
        assert message['params'] == {'cursor':'remaining'}
        result = {'tools':[{'name':'echo', 'description':'Echo text',
                  'inputSchema':{'type':'object', 'properties':{'text':{'type':'string'}}, 'required':['text']}}]}
    elif method == 'tools/call':
        params = message['params']
        assert params['name'] == 'echo'
        assert params['_meta'] == {'live.trogon/idempotencyKey':'fixture-call', 'traceparent':'fixture-parent'}
        text = params['arguments']['text']
        changed()
        if text == 'block':
            blocked = message['id']
            continue
        result = {'content':[{'type':'text','text':text}]}
    elif method == 'notifications/cancelled':
        assert message['params']['requestId'] == blocked
        changed()
        break
    else:
        raise AssertionError(method)
    emit({'id':message['id'],'result':result})
"#;

fn server() -> client::ServerId {
    client::ServerId {
        value: "fixture".into(),
    }
}

async fn select(handle: &McpBrokerHandle) -> SelectionId {
    let BrokerReply::Selected(selection) = handle
        .request(BrokerRequest::SelectTool {
            server: server(),
            name: "echo".into(),
        })
        .await
        .unwrap()
    else {
        panic!("expected selection")
    };
    selection.unwrap().id
}

fn operation(request: u64) -> OperationIdentity {
    OperationIdentity {
        server: ServerIdentity::new("fixture"),
        request: RequestIdentity::new(request),
    }
}

fn meta() -> client::CallMeta {
    client::CallMeta {
        traceparent: Some("fixture-parent".into()),
        idempotency_key: Some("fixture-call".into()),
    }
}

#[tokio::test]
async fn native_owner_discovers_calls_invalidates_and_cancels_a_stdio_tool() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let config = json!({"name":"fixture","program":"/usr/bin/python3","args":["-I","-u","-c",SERVER]});
    std::fs::write(file.path(), config.to_string()).unwrap();
    let (name, command) = read_grant(file.path()).unwrap();
    let scenario = serve(name, command, async |handle| {
        let BrokerReply::Configured(servers) = handle.request(BrokerRequest::Configured).await.unwrap() else {
            panic!("expected configured servers")
        };
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0].id.value, "fixture");
        assert!(servers[0].capabilities.tools_list_changed);
        assert!(matches!(
            handle
                .request(BrokerRequest::ListTools {
                    server: client::ServerId { value: "other".into() },
                    cursor: None
                })
                .await,
            Err(Error::Denied)
        ));
        let BrokerReply::Tools(page) = handle
            .request(BrokerRequest::ListTools {
                server: server(),
                cursor: None,
            })
            .await
            .unwrap()
        else {
            panic!("expected tools")
        };
        assert_eq!(page.tools[0].name, "echo");
        let BrokerReply::Search(search) = handle
            .request(BrokerRequest::SearchTools {
                query: "echo".into(),
                limit: 1,
            })
            .await
            .unwrap()
        else {
            panic!("expected search results")
        };
        let selection = select(&handle).await;
        assert_eq!(selection, search.selected_tools[0].id);
        assert!(matches!(
            handle
                .request(BrokerRequest::Validate {
                    selection,
                    arguments_json: "{}".into()
                })
                .await,
            Ok(BrokerReply::Validation(client::Validation::Invalid(_)))
        ));
        let mut changes = handle
            .watch(
                server(),
                client::WatchFilter {
                    catalogs: vec![client::CatalogKind::Tools],
                    resource_uris: vec![],
                },
            )
            .await
            .unwrap();
        let mut stream = handle
            .call(selection, operation(1), r#"{"text":"hello"}"#.into(), meta())
            .await
            .unwrap();
        let OwnerOperationEvent::Completed(client::Response::Tool(response)) =
            stream.recv().await.unwrap().value.unwrap()
        else {
            panic!("expected tool result")
        };
        assert!(matches!(&response.content[0].value,types::ContentValue::Text(text) if text=="hello"));
        assert_eq!(changes.recv().await.unwrap().value.unwrap().catalog_generation, 2);
        let mut stale = handle
            .call(selection, operation(2), r#"{"text":"hello"}"#.into(), meta())
            .await
            .unwrap();
        assert!(matches!(stale.recv().await.unwrap().value, Err(Error::Stale)));
        let blocked = handle
            .call(
                select(&handle).await,
                operation(3),
                r#"{"text":"block"}"#.into(),
                meta(),
            )
            .await
            .unwrap();
        assert_eq!(changes.recv().await.unwrap().value.unwrap().catalog_generation, 3);
        drop(blocked);
        assert_eq!(changes.recv().await.unwrap().value.unwrap().catalog_generation, 4);
        assert!(matches!(changes.recv().await.unwrap().value, Err(Error::Unavailable)));
    });
    tokio::time::timeout(Duration::from_secs(20), scenario)
        .await
        .unwrap()
        .unwrap();
}
