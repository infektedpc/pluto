//! BroadcastChannel bus (record 182).
//!
//! One process-global bus keyed by origin: every realm that
//! can hold a `BroadcastChannel` registers an endpoint —
//! the page realm (QuickJS `TabJs` / tok-js page), dedicated
//! workers (QuickJS thread / tok-js child via its parent),
//! and service workers (same two shapes). `postMessage`
//! publishes to every same-origin endpoint, including the
//! sender's own (the JS side skips the sending object, so
//! sibling objects in the same realm hear it and the sender
//! never does). Delivery is asynchronous: endpoints queue
//! into their realm's task loop, never a microtask.
//!
//! Cross-tab: a renderer process holds one tab, so the bus
//! alone cannot reach other tabs. Every local publish also
//! queues for the shell (`take_pending_shell`); the renderer
//! forwards it as `RendererToBrowser::BroadcastMessage`, the
//! shell fans it out to every other tab, and the receiving
//! renderer calls `inject_remote`. Message ids dedupe the
//! in-process multi-tab case (bus already delivered locally,
//! shell echo must not deliver twice). The payload is the
//! tagged structured-clone JSON the worker/SW bridges already
//! use (`tok_host::clone_value_json` shape), so Date/Map/Set/
//! BigInt/typed arrays survive; cycles throw at clone time in
//! the sending realm (the existing clone semantics).
//!
//! Origin keying: the serialized origin string. Opaque
//! origins serialize as `"null"` and therefore share a bus
//! partition — a documented deviation (browsers partition
//! opaque origins per agent cluster; Pluto's origin model
//! has no cluster id to key on yet).

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, mpsc};

/// One broadcast in flight. `data_json` is tagged
/// structured-clone JSON. `source_endpoint`/`source_object`
/// identify the sending object for sender exclusion in its
/// own realm (0 = remote / unknown).
#[derive(Debug, Clone)]
pub struct BroadcastMessage {
    pub id: String,
    pub origin: String,
    pub channel: String,
    pub data_json: String,
    pub source_endpoint: u64,
    pub source_object: u64,
    /// Shell tab id of the sender when known (0 = unknown);
    /// the shell excludes this tab from its fan-out.
    pub source_tab_id: u64,
}

struct Endpoint {
    origin: String,
    tx: mpsc::Sender<BroadcastMessage>,
    pending: Arc<AtomicUsize>,
}

#[derive(Default)]
struct Bus {
    endpoints: HashMap<u64, Endpoint>,
    /// Recently seen message ids (dedupe shell echoes).
    seen: VecDeque<String>,
    pending_shell: Vec<BroadcastMessage>,
}

static BUS: Mutex<Option<Bus>> = Mutex::new(None);
static NEXT_ENDPOINT: AtomicU64 = AtomicU64::new(1);
static NEXT_MESSAGE: AtomicU64 = AtomicU64::new(1);

fn with_bus<R>(f: impl FnOnce(&mut Bus) -> R) -> R {
    let mut guard = BUS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Bus::default))
}

fn normalize_origin(origin: &str) -> String {
    if origin.is_empty() {
        "null".to_string()
    } else {
        origin.to_string()
    }
}

/// A realm's bus endpoint. Dropping it unregisters (realm
/// teardown / navigation / worker terminate).
pub struct BroadcastEndpoint {
    pub id: u64,
    rx: Mutex<mpsc::Receiver<BroadcastMessage>>,
    pending: Arc<AtomicUsize>,
}

impl BroadcastEndpoint {
    pub fn register(origin: &str) -> Self {
        let id = NEXT_ENDPOINT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        let pending = Arc::new(AtomicUsize::new(0));
        let bus_pending = Arc::clone(&pending);
        with_bus(|bus| {
            bus.endpoints.insert(
                id,
                Endpoint {
                    origin: normalize_origin(origin),
                    tx,
                    pending: bus_pending,
                },
            );
        });
        Self {
            id,
            rx: Mutex::new(rx),
            pending,
        }
    }

    /// Update the endpoint's origin (page navigation).
    pub fn set_origin(&self, origin: &str) {
        set_endpoint_origin(self.id, origin);
    }

    /// Drain queued messages (the realm loop's task source).
    pub fn drain(&self) -> Vec<BroadcastMessage> {
        let messages: Vec<BroadcastMessage> = self
            .rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .try_iter()
            .collect();
        self.pending.fetch_sub(
            messages.len().min(self.pending.load(Ordering::Relaxed)),
            Ordering::Relaxed,
        );
        messages
    }

    pub fn has_pending(&self) -> bool {
        self.pending.load(Ordering::Relaxed) > 0
    }

    /// Blocking receive for forwarder threads (tok worker
    /// children). `None` when the endpoint unregisters.
    pub fn recv(&self) -> Option<BroadcastMessage> {
        let message = self
            .rx
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .recv()
            .ok()?;
        self.pending.fetch_sub(
            1.min(self.pending.load(Ordering::Relaxed)),
            Ordering::Relaxed,
        );
        Some(message)
    }
}

impl Drop for BroadcastEndpoint {
    fn drop(&mut self) {
        with_bus(|bus| {
            bus.endpoints.remove(&self.id);
        });
    }
}

pub fn set_endpoint_origin(id: u64, origin: &str) {
    with_bus(|bus| {
        if let Some(endpoint) = bus.endpoints.get_mut(&id) {
            endpoint.origin = normalize_origin(origin);
        }
    });
}

fn remember(bus: &mut Bus, id: &str) -> bool {
    if bus.seen.iter().any(|seen| seen == id) {
        return false;
    }
    bus.seen.push_back(id.to_string());
    while bus.seen.len() > 512 {
        bus.seen.pop_front();
    }
    true
}

fn deliver(bus: &Bus, message: &BroadcastMessage) {
    for endpoint in bus.endpoints.values() {
        if endpoint.origin == message.origin && endpoint.tx.send(message.clone()).is_ok() {
            endpoint.pending.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Publish from a local realm: deliver to same-origin
/// endpoints now, queue for shell fan-out to other tabs.
/// Returns the message id.
pub fn publish(
    origin: &str,
    channel: &str,
    data_json: String,
    source_endpoint: u64,
    source_object: u64,
    source_tab_id: u64,
) -> String {
    let seq = NEXT_MESSAGE.fetch_add(1, Ordering::Relaxed);
    let id = format!("{}-{seq}", std::process::id());
    let message = BroadcastMessage {
        id: id.clone(),
        origin: normalize_origin(origin),
        channel: channel.to_string(),
        data_json,
        source_endpoint,
        source_object,
        source_tab_id,
    };
    with_bus(|bus| {
        remember(bus, &message.id);
        deliver(bus, &message);
        bus.pending_shell.push(message);
    });
    id
}

/// Inject a broadcast that arrived from another tab via the
/// shell. Deduped by id; never re-queued for the shell.
pub fn inject_remote(message: BroadcastMessage) -> bool {
    with_bus(|bus| {
        if !remember(bus, &message.id) {
            return false;
        }
        deliver(bus, &message);
        true
    })
}

/// Drain locally-published broadcasts awaiting shell fan-out
/// (the renderer calls this each tick).
pub fn take_pending_shell() -> Vec<BroadcastMessage> {
    with_bus(|bus| std::mem::take(&mut bus.pending_shell))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Tests share the process-global bus; use unique origins
    // per test so parallel tests cannot cross-talk.
    #[test]
    fn record182_bus_same_origin_sender_endpoint_and_exclusion_data() {
        let origin = "https://bc-test-1.example";
        let a = BroadcastEndpoint::register(origin);
        let b = BroadcastEndpoint::register(origin);
        let other = BroadcastEndpoint::register("https://bc-test-other.example");
        publish(
            origin,
            "room",
            "{\"t\":\"string\",\"v\":\"hi\"}".into(),
            a.id,
            7,
            0,
        );
        let a_msgs = a.drain();
        assert_eq!(
            a_msgs.len(),
            1,
            "sender endpoint hears it (JS skips the object)"
        );
        assert_eq!(a_msgs[0].source_object, 7);
        assert_eq!(b.drain().len(), 1, "same-origin peer hears it");
        assert!(other.drain().is_empty(), "cross-origin never hears it");
        // Shell queue carries it once; remote inject dedupes.
        let pending = take_pending_shell();
        let mine: Vec<_> = pending.iter().filter(|m| m.origin == origin).collect();
        assert_eq!(mine.len(), 1);
        assert!(!inject_remote(mine[0].clone()), "echo deduped");
        assert!(b.drain().is_empty());
    }

    #[test]
    fn record182_bus_remote_inject_and_unregister() {
        let origin = "https://bc-test-2.example";
        let a = BroadcastEndpoint::register(origin);
        let remote = BroadcastMessage {
            id: "remote-1".into(),
            origin: origin.into(),
            channel: "room".into(),
            data_json: "{\"t\":\"number\",\"v\":3}".into(),
            source_endpoint: 0,
            source_object: 0,
            source_tab_id: 42,
        };
        assert!(inject_remote(remote.clone()));
        assert_eq!(a.drain().len(), 1);
        assert!(!inject_remote(remote), "second inject deduped");
        drop(a);
        let mut again = BroadcastMessage {
            id: "remote-2".into(),
            origin: origin.into(),
            channel: "room".into(),
            data_json: "null".into(),
            source_endpoint: 0,
            source_object: 0,
            source_tab_id: 42,
        };
        assert!(inject_remote(again.clone()));
        again.id = "remote-3".into();
        // No endpoint: inject still records (dedupe), delivers nowhere.
        assert!(inject_remote(again));
    }
}
