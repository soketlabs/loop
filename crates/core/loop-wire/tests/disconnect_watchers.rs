//! Regression tests for watcher cleanup when a client disconnects or shuts
//! down while a `session/attach` request is still in flight.

use std::collections::HashSet;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use loop_protocol::rpc::{methods, PeerInfo, SessionInfo};
use loop_protocol::{
    AgentBackend, BackendError, BackendInstanceId, BackendResult, Capabilities, ContentBlock,
    SessionKey, SessionRef, SessionSpec, TurnHandle, UpdateEnvelope,
};
use loop_wire::server::{serve_with_control, ServeOptions};
use loop_wire::transport::memory;
use loop_wire::{Attachment, Authority, Connection, Incoming, RuntimeControl};
use serde_json::{json, Value};
use tokio::sync::{broadcast, Notify};

const LIMIT: Duration = Duration::from_secs(10);

struct GatedRuntime {
    instance: BackendInstanceId,
    updates: broadcast::Sender<UpdateEnvelope>,
    watchers: Mutex<HashSet<u64>>,
    disconnected: Mutex<Vec<u64>>,
    events: Mutex<Vec<(&'static str, u64)>>,
    gate_attach: bool,
    entered: Notify,
    release: Notify,
    finished: Notify,
}

impl GatedRuntime {
    fn new(gate_attach: bool) -> Arc<Self> {
        let (updates, _) = broadcast::channel(16);
        Arc::new(Self {
            instance: "test".into(),
            updates,
            watchers: Mutex::new(HashSet::new()),
            disconnected: Mutex::new(Vec::new()),
            events: Mutex::new(Vec::new()),
            gate_attach,
            entered: Notify::new(),
            release: Notify::new(),
            finished: Notify::new(),
        })
    }

    fn watchers(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = self.watchers.lock().unwrap().iter().copied().collect();
        ids.sort_unstable();
        ids
    }

    fn disconnected_calls(&self) -> Vec<u64> {
        self.disconnected.lock().unwrap().clone()
    }

    fn events(&self) -> Vec<(&'static str, u64)> {
        self.events.lock().unwrap().clone()
    }

    async fn record_attach(
        &self,
        kind: &'static str,
        connection: u64,
    ) -> BackendResult<Attachment> {
        if self.gate_attach {
            self.entered.notify_one();
            self.release.notified().await;
        }
        self.watchers.lock().unwrap().insert(connection);
        self.events.lock().unwrap().push((kind, connection));
        self.finished.notify_one();
        Ok(Attachment {
            snapshot: None,
            latest_seq: 0,
            generation: 1,
            baseline: Vec::new(),
            replay: Box::new(std::iter::empty()),
        })
    }
}

#[async_trait]
impl AgentBackend for GatedRuntime {
    fn instance(&self) -> &BackendInstanceId {
        &self.instance
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }

    fn subscribe(&self) -> broadcast::Receiver<UpdateEnvelope> {
        self.updates.subscribe()
    }

    async fn new_session(&self, _spec: SessionSpec) -> BackendResult<SessionRef> {
        Err(BackendError::Unsupported("new_session".into()))
    }

    async fn load_session(
        &self,
        _session: &SessionRef,
        _spec: SessionSpec,
    ) -> BackendResult<SessionRef> {
        Err(BackendError::Unsupported("load_session".into()))
    }

    async fn prompt(
        &self,
        _session: &SessionRef,
        _input: Vec<ContentBlock>,
    ) -> BackendResult<TurnHandle> {
        Err(BackendError::Unsupported("prompt".into()))
    }

    fn cancel(&self, _session: &SessionRef) {}

    fn is_busy(&self, _session: &SessionRef) -> bool {
        false
    }

    async fn shutdown(&self) {}
}

#[async_trait]
impl RuntimeControl for GatedRuntime {
    async fn list(&self) -> BackendResult<Vec<SessionInfo>> {
        Ok(Vec::new())
    }

    async fn close(&self, _session: &SessionRef, _force: bool) -> BackendResult<()> {
        Ok(())
    }

    async fn attach(&self, _session: &SessionRef, _after_seq: u64) -> BackendResult<Attachment> {
        Err(BackendError::Unsupported("attach".into()))
    }

    async fn attach_watching(
        &self,
        connection: u64,
        _session: &SessionRef,
        _after_seq: u64,
    ) -> BackendResult<Attachment> {
        self.record_attach("attach_watching", connection).await
    }

    async fn attach_snapshot_watching(
        &self,
        connection: u64,
        _session: &SessionRef,
        _after_seq: u64,
    ) -> BackendResult<Attachment> {
        self.record_attach("attach_snapshot_watching", connection)
            .await
    }

    async fn disconnected(&self, connection: u64) {
        self.disconnected.lock().unwrap().push(connection);
        self.events
            .lock()
            .unwrap()
            .push(("disconnected", connection));
        self.watchers.lock().unwrap().remove(&connection);
    }
}

fn session_ref(key: &str) -> SessionRef {
    SessionRef {
        instance: "test".into(),
        key: SessionKey(key.into()),
        native_id: key.into(),
    }
}

async fn connect_initialized(
    rt: &Arc<GatedRuntime>,
    branch_reset: bool,
) -> (
    Arc<Connection>,
    loop_wire::server::Served,
    tokio::task::JoinHandle<()>,
) {
    let (server, client) = memory();
    let served = serve_with_control(
        rt.clone(),
        rt.clone(),
        server,
        PeerInfo {
            name: "test-server".into(),
            version: "0.1".into(),
        },
        ServeOptions {
            owns_backend: false,
            authority: Authority::HostLocal,
        },
    );
    let (conn, mut incoming) = Connection::new(client);
    let reader_conn = conn.clone();
    let reader = tokio::spawn(async move {
        while let Some(message) = incoming.recv().await {
            if let Incoming::Response { id, result } = message {
                reader_conn.resolve(id, result).await;
            }
        }
        reader_conn.fail_pending().await;
    });
    let init: Value = conn
        .request(
            methods::INITIALIZE,
            json!({
                "protocol_version": 1,
                "client_info": { "name": "test-client", "version": "0.1" },
                "client_capabilities": {
                    "interact": false,
                    "branch_reset": branch_reset
                }
            }),
        )
        .await
        .unwrap();
    assert_eq!(init["protocol_version"], 1);
    (conn, served, reader)
}

#[tokio::test]
async fn in_flight_attach_does_not_leak_watcher_on_disconnect() {
    tokio::time::timeout(LIMIT, async {
        for (branch_reset, expected_method) in [
            (false, "attach_watching"),
            (true, "attach_snapshot_watching"),
        ] {
            let rt = GatedRuntime::new(true);
            let (conn, served, reader) = connect_initialized(&rt, branch_reset).await;
            let session = session_ref("s1");

            // Start session/attach in the background and pause right before it
            // registers the watcher.
            let attach_conn = conn.clone();
            let attach_task = tokio::spawn(async move {
                let _ = attach_conn
                    .request(
                        methods::SESSION_ATTACH,
                        json!({ "session": session, "after_seq": 0 }),
                    )
                    .await;
            });
            rt.entered.notified().await;

            // Disconnect while attach_*_watching is still in flight.
            conn.close();
            drop(conn);
            let _ = attach_task.await;
            let _ = reader.await;

            // disconnected() must still be waiting on the in-flight attach.
            tokio::time::sleep(Duration::from_millis(20)).await;
            assert!(
                rt.disconnected_calls().is_empty(),
                "branch_reset={branch_reset}: disconnected() ran while attach was still in flight"
            );

            rt.release.notify_one();
            rt.finished.notified().await;
            served.done.await.unwrap();

            assert!(
                rt.watchers().is_empty(),
                "branch_reset={branch_reset}: leaked watcher(s) {:?} after disconnect",
                rt.watchers()
            );
            let disconnected = rt.disconnected_calls();
            assert_eq!(
                disconnected.len(),
                1,
                "branch_reset={branch_reset}: expected exactly one disconnected() call"
            );
            let id = disconnected[0];
            assert_eq!(
                rt.events(),
                vec![(expected_method, id), ("disconnected", id)],
                "branch_reset={branch_reset}: disconnected() must run after {expected_method}"
            );
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn in_flight_attach_does_not_leak_watcher_on_shutdown_request() {
    tokio::time::timeout(LIMIT, async {
        let rt = GatedRuntime::new(true);
        let (conn, served, reader) = connect_initialized(&rt, false).await;
        let session = session_ref("s1");

        let attach_conn = conn.clone();
        let attach_task = tokio::spawn(async move {
            let _ = attach_conn
                .request(
                    methods::SESSION_ATTACH,
                    json!({ "session": session, "after_seq": 0 }),
                )
                .await;
        });
        rt.entered.notified().await;

        // Send shutdown while the attach request is still in flight. The server
        // closes the connection right after queueing the shutdown reply, so the
        // client may observe RpcError::Closed instead of Ok.
        let _ = conn.request(methods::SHUTDOWN, json!({})).await;
        conn.close();
        drop(conn);
        let _ = attach_task.await;
        let _ = reader.await;

        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            rt.disconnected_calls().is_empty(),
            "disconnected() ran while attach was still in flight during shutdown"
        );

        rt.release.notify_one();
        rt.finished.notified().await;
        served.done.await.unwrap();

        assert!(
            rt.watchers().is_empty(),
            "leaked watcher(s) {:?} after shutdown request",
            rt.watchers()
        );
        let disconnected = rt.disconnected_calls();
        assert_eq!(disconnected.len(), 1);
        let id = disconnected[0];
        assert_eq!(
            rt.events(),
            vec![("attach_watching", id), ("disconnected", id)]
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn multiple_in_flight_attaches_all_finish_before_disconnected() {
    tokio::time::timeout(LIMIT, async {
        let rt = GatedRuntime::new(true);
        let (conn, served, reader) = connect_initialized(&rt, false).await;

        let mut attach_tasks = Vec::new();
        for key in ["s1", "s2"] {
            let attach_conn = conn.clone();
            let session = session_ref(key);
            attach_tasks.push(tokio::spawn(async move {
                let _ = attach_conn
                    .request(
                        methods::SESSION_ATTACH,
                        json!({ "session": session, "after_seq": 0 }),
                    )
                    .await;
            }));
            rt.entered.notified().await;
        }

        conn.close();
        drop(conn);
        for task in attach_tasks {
            let _ = task.await;
        }
        let _ = reader.await;

        // Release only the first attach; disconnected() must still wait for
        // the second in-flight attach to finish.
        rt.release.notify_one();
        rt.finished.notified().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(
            rt.disconnected_calls().is_empty(),
            "disconnected() ran before all in-flight attaches finished"
        );

        rt.release.notify_one();
        rt.finished.notified().await;
        served.done.await.unwrap();

        assert!(
            rt.watchers().is_empty(),
            "leaked watcher(s) {:?} after concurrent attaches",
            rt.watchers()
        );
        let disconnected = rt.disconnected_calls();
        assert_eq!(disconnected.len(), 1);
        let id = disconnected[0];
        assert_eq!(
            rt.events(),
            vec![
                ("attach_watching", id),
                ("attach_watching", id),
                ("disconnected", id),
            ]
        );
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn rapid_attach_and_disconnect_cycles_leave_no_watchers() {
    tokio::time::timeout(LIMIT, async {
        let rt = GatedRuntime::new(false);
        let session = session_ref("s1");

        for _ in 0..32 {
            let (conn, served, reader) = connect_initialized(&rt, false).await;
            let attach_conn = conn.clone();
            let s = session.clone();
            let attach_task = tokio::spawn(async move {
                let _ = attach_conn
                    .request(
                        methods::SESSION_ATTACH,
                        json!({ "session": s, "after_seq": 0 }),
                    )
                    .await;
            });
            tokio::task::yield_now().await;
            conn.close();
            drop(conn);
            let _ = attach_task.await;
            let _ = reader.await;
            served.done.await.unwrap();
        }

        assert!(
            rt.watchers().is_empty(),
            "leaked watcher(s) {:?} after rapid attach/disconnect cycles",
            rt.watchers()
        );
        assert_eq!(rt.disconnected_calls().len(), 32);
    })
    .await
    .unwrap();
}
