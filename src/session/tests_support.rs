//! Test helpers shared by the session tests: a fake backend and temporary folders.
use super::*;

pub(super) struct MockBackend {
    pub(super) options: std::sync::Mutex<HashMap<String, String>>,
    sent: std::sync::Mutex<Vec<String>>,
    responses: std::sync::Mutex<Vec<(String, String)>>,
    fail_send: std::sync::atomic::AtomicBool,
}

impl MockBackend {
    pub(super) fn new(fail_send: bool) -> Arc<Self> {
        Arc::new(Self {
            options: Default::default(),
            sent: std::sync::Mutex::new(Vec::new()),
            responses: std::sync::Mutex::new(Vec::new()),
            fail_send: std::sync::atomic::AtomicBool::new(fail_send),
        })
    }

    pub(super) fn sent_prompts(&self) -> Vec<String> {
        self.sent.lock().unwrap().clone()
    }

    pub(super) fn perm_responses(&self) -> Vec<(String, String)> {
        self.responses.lock().unwrap().clone()
    }
}

impl Backend for MockBackend {
    fn send(&self, text: &str, _atts: &[Attachment]) -> Result<(), String> {
        if self.fail_send.load(Ordering::Acquire) {
            return Err("mock send failure".to_string());
        }
        self.sent.lock().unwrap().push(text.to_string());
        Ok(())
    }

    fn respond(&self, request_id: &str, decision: &str) -> Result<(), String> {
        self.responses
            .lock()
            .unwrap()
            .push((request_id.to_string(), decision.to_string()));
        Ok(())
    }

    fn interrupt(&self) -> Result<(), String> {
        Ok(())
    }

    fn set_option(&self, key: &str, value: &str) -> Result<(), String> {
        self.options
            .lock()
            .unwrap()
            .insert(key.into(), value.into());
        Ok(())
    }

    fn stop(&self) {}

    fn pids(&self) -> Vec<u32> {
        Vec::new()
    }
}

static TEST_TMP_SEQ: AtomicU64 = AtomicU64::new(0);

pub(super) fn temp_session_dir(tag: &str) -> PathBuf {
    let seq = TEST_TMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "feather-session-test-{tag}-{}-{seq}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}
