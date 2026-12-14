//! Optional AX and browser metadata. Frame acquisition never waits for this worker.
use super::*;
use crate::slippy::{
    BridgeReply, InspectPoint,
    evidence::{self, Page},
    visual_pack::Element,
};
use scrawl_capture::{
    visual::{Pin, ViewId},
    windows::RawWindow,
};
use std::{collections::VecDeque, sync::Condvar, time::Instant};

#[derive(Clone, PartialEq)]
pub(super) struct Scene {
    pub pid: i32,
    pub window: u32,
    pub app: String,
    pub bundle: String,
    pub bounds: [f64; 4],
    pub covered: Vec<[f64; 4]>,
}

pub(super) fn contains([x, y, w, h]: [f64; 4], [px, py]: [f32; 2]) -> bool {
    (x..x + w).contains(&f64::from(px)) && (y..y + h).contains(&f64::from(py))
}

impl Scene {
    pub fn screen(bounds: [f64; 4]) -> Self {
        Self {
            pid: 0,
            window: 0,
            app: "Screen".into(),
            bundle: String::new(),
            bounds,
            covered: vec![],
        }
    }
    pub fn private(&self) -> bool {
        scrawl_capture::capture::visual::private_bundle(&self.bundle)
            || matches!(
                self.app.to_ascii_lowercase().as_str(),
                "1password" | "1password 7" | "bitwarden" | "keychain access" | "passwords"
            )
    }
    pub fn at(point: [f32; 2]) -> Option<Self> {
        use objc2_app_kit::NSRunningApplication;
        let windows = scrawl_capture::windows::raw_windows();
        let (w, covered) = owner(&windows, point)?;
        let bundle = objc2::rc::autoreleasepool(|_| {
            NSRunningApplication::runningApplicationWithProcessIdentifier(w.pid)?
                .bundleIdentifier()
                .map(|id| id.to_string())
        })
        .unwrap_or_default();
        Some(Self {
            pid: w.pid,
            window: w.id,
            app: w.owner.clone(),
            bundle,
            bounds: w.bounds,
            covered,
        })
    }
}

fn owner(windows: &[RawWindow], point: [f32; 2]) -> Option<(&RawWindow, Vec<[f64; 4]>)> {
    let mut covered = vec![];
    for w in windows {
        if w.alpha <= 0.01 || w.pid == std::process::id() as i32 {
            continue;
        }
        if contains(w.bounds, point) {
            if w.pid <= 0
                || w.layer < 0
                || scrawl_capture::windows::is_passive_system_owner(&w.owner)
            {
                return None;
            }
            return Some((w, covered));
        }
        covered.push(w.bounds);
    }
    None
}

#[derive(Clone)]
pub(super) struct Job {
    pub view: ViewId,
    pub scene_gen: u64,
    pub scene: Scene,
    pub point: [f32; 2],
    pub target: Option<Pin>,
    pub speculative: bool,
}

pub(super) struct Ready {
    pub job: Job,
    pub at: Instant,
    pub finished: CaptureInstant,
    pub secure: Vec<[f64; 4]>,
    pub page: Option<Page>,
    pub element: Option<Element>,
    pub changed: bool,
}

#[derive(PartialEq)]
struct Document {
    tab: i32,
    url: String,
    revision: Option<u32>,
    nonce: Option<String>,
    viewport: Option<u32>,
}

impl Document {
    fn verified(reply: &BridgeReply, url: &str) -> Option<Self> {
        if reply.url.as_deref() != Some(url) {
            return None;
        }
        let v2 = reply
            .caps
            .as_ref()
            .is_some_and(|c| c.iter().any(|x| x == "hits"));
        if v2
            && (reply.document_nonce.as_ref().is_none_or(String::is_empty)
                || reply.viewport_seq.is_none())
        {
            return None;
        }
        Some(Self {
            tab: reply.tab_id?,
            url: url.into(),
            revision: reply.site_rev,
            nonce: reply.document_nonce.clone(),
            viewport: reply.viewport_seq,
        })
    }
}

#[derive(Default)]
struct Browser {
    pinned: Option<(ViewId, u64, Document)>,
}

impl Browser {
    fn inspect(&mut self, result: &mut Ready, web: ([f64; 4], String)) {
        let job = &result.job;
        let (rect, url) = web;
        if !contains(rect, job.point) {
            return;
        }
        // AX already verified the WebArea owner. The bridge can enrich
        // this with a revision and selectors when the active tab agrees.
        result.page = Page::verified(&url, None);
        if !super::super::context_probe::is_chromium(Some(&job.scene.bundle))
            || scrawl_capture::capture::frontmost_external_pid() != Some(job.scene.pid)
            || Scene::at(job.point).as_ref() != Some(&job.scene)
        {
            return;
        }
        let [x, y, w, h] = rect;
        let point = |pin: Pin| InspectPoint {
            point_id: Some(pin.0),
            x: None,
            y: None,
            rx: Some((job.point[0] as f64 - x) / w),
            ry: Some((job.point[1] as f64 - y) / h),
        };
        let timeout = Duration::from_millis(120);
        let prev = self
            .pinned
            .as_ref()
            .filter(|(v, g, _)| (*v, *g) == (job.view, job.scene_gen))
            .map(|(_, _, d)| d);
        // Pin only after the active tab agrees with this PID's AXWebArea.
        if job.target.is_some() && prev.is_none() {
            return;
        }
        if prev.is_some_and(|d| d.url != url) {
            result.changed = true;
            self.pinned = None;
            return;
        }
        // A fresh view check must ask for the active tab, otherwise a
        // switched-away pinned tab could keep answering indefinitely.
        let tab = job.target.and_then(|_| prev.map(|d| d.tab));
        let Some(reply) =
            slippy::inspect_at(tab, job.target.into_iter().map(point).collect(), timeout)
        else {
            return;
        };
        let Some(doc) = Document::verified(&reply, &url) else {
            result.changed = prev.is_some();
            self.pinned = None;
            return;
        };
        if prev.is_some_and(|d| d != &doc) {
            result.changed = true;
            self.pinned = None;
            return;
        }
        if scrawl_capture::capture::frontmost_external_pid() != Some(job.scene.pid)
            || Scene::at(job.point).as_ref() != Some(&job.scene)
        {
            return;
        }
        result.page = Page::verified(&doc.url, doc.revision);
        self.pinned = Some((job.view, job.scene_gen, doc));
        // inspect_at validates v2 correlation and synthesizes hits via
        // serial single-point requests for legacy bridges.
        if let Some(pin) = job.target
            && let Some(hit) = reply
                .hits
                .unwrap_or_default()
                .into_iter()
                .find(|h| h.point_id == pin.0)
                .and_then(|h| h.hit)
        {
            result.element = Some(Element::Dom {
                selector: evidence::selector(&hit.selector),
                text: evidence::label(&hit.text),
            });
        }
    }
}

#[derive(Default)]
struct Queue {
    pending: VecDeque<Job>,
    closed: bool,
}
impl Queue {
    fn push(&mut self, job: Job) {
        if self.closed || job.scene.pid == 0 || job.scene.private() {
            return;
        }
        if let Some(shadow) = self
            .pending
            .iter_mut()
            .find(|j| (j.view, j.target) == (job.view, job.target))
        {
            *shadow = job;
            return;
        }
        if self.pending.len() >= 8 {
            if let Some(i) = self.pending.iter().position(|j| j.speculative) {
                self.pending.remove(i);
            } else if job.speculative {
                return;
            } else {
                self.pending.pop_front();
            }
        }
        self.pending.push_back(job);
    }
}

#[derive(Default)]
struct Pending(Mutex<Queue>, Condvar);
pub(super) struct Probe {
    queue: Arc<Pending>,
    pub ready: mpsc::Receiver<Ready>,
}

impl Probe {
    pub fn start() -> std::io::Result<Self> {
        let queue = Arc::<Pending>::default();
        let pending = queue.clone();
        let (tx, ready) = mpsc::sync_channel(8);
        std::thread::Builder::new()
            .name("hex-slippy-probe".into())
            .spawn(move || {
                let mut browser = Browser::default();
                loop {
                    let job = {
                        let mut q = pending
                            .1
                            .wait_while(pending.0.lock().unwrap(), |q| {
                                !q.closed && q.pending.is_empty()
                            })
                            .unwrap();
                        if q.closed {
                            break;
                        }
                        q.pending.pop_front().unwrap()
                    };
                    if Scene::at(job.point).as_ref() != Some(&job.scene) {
                        continue;
                    }
                    let ax = crate::accessibility::visual::read(job.scene.pid, job.point);
                    if pending.0.lock().unwrap().closed {
                        break;
                    }
                    let mut result = Ready {
                        job,
                        at: Instant::now(),
                        finished: CaptureInstant::ZERO,
                        secure: ax.secure,
                        page: None,
                        changed: false,
                        element: ax.target.map(|(role, label)| Element::Ax {
                            role: evidence::label(&role),
                            label: evidence::label(&label),
                        }),
                    };
                    if let Some(web) = ax.web {
                        browser.inspect(&mut result, web);
                    }
                    if Scene::at(result.job.point).as_ref() == Some(&result.job.scene) {
                        result.finished = CaptureInstant::now();
                        let _ = tx.try_send(result);
                    }
                }
            })?;
        Ok(Self { queue, ready })
    }
    pub fn request(&self, job: Job) {
        self.queue.0.lock().unwrap().push(job);
        self.queue.1.notify_one();
    }
}
impl Drop for Probe {
    fn drop(&mut self) {
        let mut q = self.queue.0.lock().unwrap();
        q.closed = true;
        q.pending.clear();
        self.queue.1.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ax_web_area_supplies_a_scrubbed_url_without_a_chromium_bridge() {
        let mut scene = super::super::tests::scene("Browser");
        scene.bundle = "com.apple.Safari".into();
        let rect = scene.bounds;
        let mut result = Ready {
            job: Job {
                view: ViewId(1),
                scene_gen: 1,
                scene,
                point: [-100., 20.],
                target: Some(Pin(1)),
                speculative: false,
            },
            at: Instant::now(),
            finished: CaptureInstant::ZERO,
            secure: vec![],
            page: None,
            element: None,
            changed: false,
        };
        Browser::default().inspect(
            &mut result,
            (
                rect,
                "https://example.org/docs?token=private#fragment".into(),
            ),
        );
        let page = result.page.unwrap();
        assert_eq!(page.url, "https://example.org/docs");
        assert_eq!(page.revision, None);
        assert!(result.element.is_none());
    }

    #[test]
    fn queue_coalesces_and_evicts_speculation_first() {
        let mut q = Queue::default();
        let mut job = Job {
            view: ViewId(1),
            scene_gen: 1,
            scene: super::super::tests::scene("Example"),
            point: [1., 2.],
            target: None,
            speculative: false,
        };
        for id in 1..=9 {
            job.target = Some(Pin(id));
            job.speculative = id == 4;
            q.push(job.clone());
        }
        job.point = [3., 4.];
        q.push(job);
        assert_eq!(q.pending.len(), 8);
        assert!(q.pending.iter().all(|j| !j.speculative));
        assert_eq!(q.pending[7].point, [3., 4.]);
        assert_eq!(q.pending[0].target, Some(Pin(1)));
    }
    #[test]
    fn document_identity_includes_tab_nonce_viewport_and_revision() {
        let url = "https://example.org";
        let json = serde_json::json!({"status":"verified","url":url,"tab_id":4,"site_rev":3,"document_nonce":"a","viewport_seq":1,"caps":["hits"]});
        let parse = |value| Document::verified(&serde_json::from_value(value).unwrap(), url);
        let baseline = parse(json.clone()).unwrap();
        for (field, value) in [
            ("tab_id", 5.into()),
            ("document_nonce", "b".into()),
            ("viewport_seq", 2.into()),
            ("site_rev", 4.into()),
        ] {
            let mut other = json.clone();
            other[field] = value;
            assert!(baseline != parse(other).unwrap());
        }
        let mut incomplete = json;
        incomplete["document_nonce"] = serde_json::Value::Null;
        assert!(parse(incomplete).is_none());
    }
    #[test]
    fn window_hit_skips_hex_and_ignores_front_window_elsewhere() {
        let window = |pid, bounds| RawWindow {
            id: pid as u32,
            pid,
            owner: "Example".into(),
            title: String::new(),
            bounds,
            layer: 0,
            alpha: 1.,
        };
        let full = [0., 0., 400., 300.];
        let windows = [
            window(std::process::id() as i32, full),
            window(23, [0., 0., 30., 30.]),
            window(42, full),
        ];
        let (hit, covered) = owner(&windows, [120., 130.]).unwrap();
        assert_eq!(hit.pid, 42);
        assert_eq!(covered, [windows[1].bounds]);
    }
}
