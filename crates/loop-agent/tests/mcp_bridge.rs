//! Regression tests for the MCP tool bridge: cancellation and lock release.
#![cfg(feature = "mcp")]

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use loop_agent::harness::mcp::bridge::mcp_tools_to_agent_tools_async;
use loop_mcp::client::{McpClientManager, McpConnection};
use loop_mcp::server::ToolOutputContent;
use loop_mcp::{McpServer, ToolDef, ToolOutput, ToolProvider};
use rmcp::ServiceExt;
use serde_json::{json, Value};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

struct GatedProvider {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
}

#[async_trait]
impl ToolProvider for GatedProvider {
    fn list_tools(&self) -> Vec<ToolDef> {
        vec![
            ToolDef {
                name: "slow_tool".into(),
                description: "blocks until released".into(),
                parameters: json!({"type": "object", "properties": {}}),
            },
            ToolDef {
                name: "fast_tool".into(),
                description: "returns immediately".into(),
                parameters: json!({"type": "object", "properties": {}}),
            },
        ]
    }

    async fn call_tool(&self, name: &str, _args: Value) -> Result<ToolOutput, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if name == "slow_tool" {
            self.started.notify_one();
            self.release.notified().await;
        }
        Ok(ToolOutput {
            content: vec![ToolOutputContent::Text(format!("ok:{name}"))],
            is_error: false,
        })
    }
}

struct InMemoryServer {
    calls: Arc<AtomicUsize>,
    started: Arc<Notify>,
    release: Arc<Notify>,
    task: tokio::task::JoinHandle<()>,
}

async fn connect_in_memory(manager: &McpClientManager, name: &str) -> InMemoryServer {
    let calls = Arc::new(AtomicUsize::new(0));
    let started = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let provider = Arc::new(GatedProvider {
        calls: Arc::clone(&calls),
        started: Arc::clone(&started),
        release: Arc::clone(&release),
    });
    let (client_io, server_io) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(async move {
        if let Ok(running) = McpServer::new(provider).serve(server_io).await {
            let _ = running.waiting().await;
        }
    });
    let client = ().serve(client_io).await.expect("connect in-memory MCP");
    let tools = client.list_tools(None).await.expect("list_tools").tools;
    manager.connections().write().await.insert(
        name.to_owned(),
        McpConnection {
            name: name.to_owned(),
            client,
            tools,
        },
    );
    InMemoryServer {
        calls,
        started,
        release,
        task,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_tool_call_respects_cancellation() {
    let manager = Arc::new(McpClientManager::new());
    let server = connect_in_memory(&manager, "slow").await;

    let tools = mcp_tools_to_agent_tools_async(manager.connections()).await;
    let slow = tools
        .iter()
        .find(|t| t.name == "mcp__slow__slow_tool")
        .expect("slow tool bridged")
        .clone();
    let fast = tools
        .iter()
        .find(|t| t.name == "mcp__slow__fast_tool")
        .expect("fast tool bridged")
        .clone();

    // Pre-cancelled token returns immediately without invoking the server.
    let pre_cancelled = CancellationToken::new();
    pre_cancelled.cancel();
    let err = (slow.execute)("0".into(), json!({}), Some(pre_cancelled), None)
        .await
        .unwrap_err();
    assert_eq!(err, "cancelled");
    assert_eq!(server.calls.load(Ordering::SeqCst), 0);

    // Normal call still succeeds.
    let ok = (fast.execute)("1".into(), json!({}), None, None)
        .await
        .unwrap();
    assert!(matches!(
        &ok.content[0],
        loop_ai::ToolResultContent::Text(t) if t.text == "ok:fast_tool"
    ));

    // In-flight call cancels promptly when the token fires.
    let cancel = CancellationToken::new();
    let c2 = cancel.clone();
    let call =
        tokio::spawn(async move { (slow.execute)("2".into(), json!({}), Some(c2), None).await });
    tokio::time::timeout(Duration::from_secs(5), server.started.notified())
        .await
        .expect("slow_tool started");

    cancel.cancel();
    let res = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("cancelled MCP tool call must return promptly")
        .unwrap();
    assert_eq!(res.unwrap_err(), "cancelled");

    // Release the cancelled server handler and verify the peer remains healthy.
    server.release.notify_one();
    let after = tokio::time::timeout(
        Duration::from_secs(2),
        (fast.execute)("3".into(), json!({}), None, None),
    )
    .await
    .expect("peer remains usable after cancellation")
    .unwrap();
    assert!(matches!(
        &after.content[0],
        loop_ai::ToolResultContent::Text(t) if t.text == "ok:fast_tool"
    ));

    manager.disconnect_all().await;
    server.task.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_tool_call_does_not_deadlock_disconnect_or_disconnect_all() {
    // 1. disconnect(name) completes while a slow tool call is in flight.
    let manager = Arc::new(McpClientManager::new());
    let server = connect_in_memory(&manager, "slow").await;
    let tools = mcp_tools_to_agent_tools_async(manager.connections()).await;
    let slow = tools
        .iter()
        .find(|t| t.name == "mcp__slow__slow_tool")
        .expect("slow tool bridged")
        .clone();

    let call = tokio::spawn(async move { (slow.execute)("1".into(), json!({}), None, None).await });
    tokio::time::timeout(Duration::from_secs(5), server.started.notified())
        .await
        .expect("slow_tool started");

    let disconnected = tokio::time::timeout(Duration::from_secs(2), manager.disconnect("slow"))
        .await
        .expect("disconnect must not deadlock while an MCP tool call is in flight");
    assert!(disconnected);

    let call_res = tokio::time::timeout(Duration::from_secs(2), call)
        .await
        .expect("in-flight call settles after disconnect")
        .unwrap();
    assert!(call_res.is_err(), "{call_res:?}");

    server.release.notify_one();
    server.task.abort();

    // 2. disconnect_all() completes while a slow tool call is in flight.
    let server2 = connect_in_memory(&manager, "slow2").await;
    let tools2 = mcp_tools_to_agent_tools_async(manager.connections()).await;
    let slow2 = tools2
        .iter()
        .find(|t| t.name == "mcp__slow2__slow_tool")
        .expect("slow2 tool bridged")
        .clone();

    let call2 =
        tokio::spawn(async move { (slow2.execute)("2".into(), json!({}), None, None).await });
    tokio::time::timeout(Duration::from_secs(5), server2.started.notified())
        .await
        .expect("slow2 tool started");

    tokio::time::timeout(Duration::from_secs(2), manager.disconnect_all())
        .await
        .expect("disconnect_all must not deadlock while an MCP tool call is in flight");

    let call2_res = tokio::time::timeout(Duration::from_secs(2), call2)
        .await
        .expect("in-flight call settles after disconnect_all")
        .unwrap();
    assert!(call2_res.is_err(), "{call2_res:?}");

    server2.release.notify_one();
    server2.task.abort();
}
