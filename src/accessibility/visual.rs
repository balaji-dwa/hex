//! PID-scoped read-only AX inspection. No field values or selections.
use super::*;

unsafe extern "C" {
    fn AXUIElementCopyElementAtPosition(
        app: AxUiElementRef,
        x: f32,
        y: f32,
        hit: *mut AxUiElementRef,
    ) -> i32;
    fn AXUIElementGetPid(element: AxUiElementRef, pid: *mut i32) -> i32;
}

pub(crate) struct Reading {
    pub secure: Vec<[f64; 4]>,
    pub web: Option<([f64; 4], String)>,
    pub target: Option<(String, String)>,
}

struct Budget(Instant);
impl Budget {
    fn check(&self, el: &CfObject) -> Option<()> {
        let left = self.0.checked_duration_since(Instant::now())?;
        // SAFETY: all elements are retained AX objects owned by this worker.
        (left.as_millis() > 0
            && unsafe { AXUIElementSetMessagingTimeout(el.0, left.as_secs_f32()) } == 0)
            .then_some(())
    }
    fn pair(&self, el: &CfObject, key: &CStr, kind: u32) -> Option<[f64; 2]> {
        self.check(el)?;
        let value = copy_attribute(el, key)?;
        let mut out = [0f64; 2];
        // SAFETY: CGPoint and CGSize each consist of two doubles on macOS.
        unsafe {
            (CFGetTypeID(value.0) == AXValueGetTypeID()
                && AXValueGetValue(value.0, kind, out.as_mut_ptr().cast()))
            .then_some(out)
        }
    }
    fn rect(&self, el: &CfObject) -> Option<[f64; 4]> {
        let [x, y] = self.pair(el, c"AXPosition", 1)?;
        let [w, h] = self.pair(el, c"AXSize", 2)?;
        (w > 0. && h > 0.).then_some([x, y, w, h])
    }
    fn secure(&self, el: &CfObject, role: &str) -> Option<bool> {
        self.check(el)?;
        Some(
            role == "AXSecureTextField"
                || (matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox")
                    && copy_string(el, c"AXSubrole").as_deref() == Some("AXSecureTextField")),
        )
    }
}

/// Resolve the hit's containing window, never the unrelated focused window.
/// A scan that exceeds either bound cannot authorize a frame.
pub(crate) fn read(pid: i32, point: [f32; 2], scan: bool) -> Option<Reading> {
    let budget = Budget(Instant::now() + Duration::from_millis(80));
    let app = foreign_application(pid)?;
    budget.check(&app)?;
    let mut hit = ptr::null();
    // SAFETY: the application is retained and the out-pointer receives a +1 element.
    if unsafe { AXUIElementCopyElementAtPosition(app.0, point[0], point[1], &mut hit) } != 0 {
        return None;
    }
    let mut cur = bounded_element(hit)?;
    let mut owner = 0;
    if unsafe { AXUIElementGetPid(cur.0, &mut owner) } != 0 || owner != pid {
        return None;
    }
    budget.check(&cur)?;
    let window = if scan {
        Some(copy_element(&cur, c"AXWindow")?)
    } else {
        None
    };
    let mut reading = Reading {
        secure: vec![],
        web: None,
        target: None,
    };
    for depth in 0..40 {
        budget.check(&cur)?;
        let role = copy_string(&cur, c"AXRole")?;
        if budget.secure(&cur, &role)? {
            reading.secure.push(budget.rect(&cur)?);
            reading.target = None;
            break;
        }
        if depth == 0 {
            budget.check(&cur)?;
            let label = copy_string(&cur, c"AXTitle")
                .or_else(|| copy_string(&cur, c"AXDescription"))
                .unwrap_or_default();
            reading.target = Some((role.clone(), label));
        }
        if role == "AXWebArea" {
            let rect = budget.rect(&cur)?;
            budget.check(&cur)?;
            reading.web = copy_url(&cur, c"AXURL").map(|url| (rect, url));
            break;
        }
        if role == "AXWindow" {
            break;
        }
        budget.check(&cur)?;
        let Some(parent) = copy_element(&cur, c"AXParent") else {
            break;
        };
        cur = parent;
    }
    if let Some(window) = window {
        let mut queue = VecDeque::from([window]);
        let mut left = 512;
        while let Some(el) = queue.pop_front() {
            budget.check(&el)?;
            let role = copy_string(&el, c"AXRole")?;
            if budget.secure(&el, &role)? {
                reading.secure.push(budget.rect(&el)?);
                continue;
            }
            if matches!(
                role.as_str(),
                "AXStaticText" | "AXImage" | "AXButton" | "AXLink" | "AXTextField" | "AXTextArea"
            ) {
                continue;
            }
            budget.check(&el)?;
            let children = copy_elements_up_to(&el, c"AXChildren", left + 1);
            left = left.checked_sub(children.len())?;
            queue.extend(children);
        }
    }
    (Instant::now() < budget.0).then_some(reading)
}
