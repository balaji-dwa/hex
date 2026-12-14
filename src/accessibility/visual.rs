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
    pub secure: Option<SecureMask>,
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
        (w > 0. && h > 0. && [x, y, w, h].into_iter().all(f64::is_finite)).then_some([x, y, w, h])
    }
    fn secure(&self, el: &CfObject, role: &str) -> Option<bool> {
        self.check(el)?;
        secure_role(role, || copy_string(el, c"AXSubrole"))
    }
}

fn secure_role(role: &str, subrole: impl FnOnce() -> Option<String>) -> Option<bool> {
    match role {
        "AXSecureTextField" => Some(true),
        "AXTextField" | "AXTextArea" | "AXComboBox" => {
            Some(subrole().filter(|value| !value.is_empty())? == "AXSecureTextField")
        }
        _ => Some(false),
    }
}

#[derive(Debug, PartialEq)]
pub(crate) struct SecureMask(pub Vec<[f64; 4]>);

#[derive(Debug)]
pub(crate) struct IncompleteScan;

type Scan = Result<SecureMask, IncompleteScan>;

impl SecureMask {
    pub fn confirmed_by(&self, fresh: Scan) -> bool {
        fresh.as_ref().is_ok_and(|mask| mask == self)
    }
}

fn scan_window(budget: &Budget, hit: &CfObject) -> Scan {
    budget.check(hit).ok_or(IncompleteScan)?;
    let window = copy_element(hit, c"AXWindow").ok_or(IncompleteScan)?;
    let mut queue = VecDeque::from([window]);
    let mut left = 512usize;
    let mut fields = Vec::new();
    while let Some(el) = queue.pop_front() {
        budget.check(&el).ok_or(IncompleteScan)?;
        let role = copy_string(&el, c"AXRole").ok_or(IncompleteScan)?;
        if budget.secure(&el, &role).ok_or(IncompleteScan)? {
            fields.push(budget.rect(&el).ok_or(IncompleteScan)?);
        } else if !matches!(
            role.as_str(),
            "AXStaticText" | "AXImage" | "AXButton" | "AXLink" | "AXTextField" | "AXTextArea"
        ) {
            budget.check(&el).ok_or(IncompleteScan)?;
            let children = element_items(&el, c"AXChildren", left + 1).ok_or(IncompleteScan)?;
            for child in children {
                left = left.checked_sub(1).ok_or(IncompleteScan)?;
                queue.push_back(child.ok_or(IncompleteScan)?);
            }
        }
    }
    if Instant::now() >= budget.0 {
        return Err(IncompleteScan);
    }
    Ok(SecureMask(fields))
}

pub(crate) fn scan(pid: i32, point: [f32; 2]) -> Scan {
    let budget = Budget(Instant::now() + Duration::from_millis(80));
    let hit = hit_test(&budget, pid, point).ok_or(IncompleteScan)?;
    scan_window(&budget, &hit)
}

fn hit_test(budget: &Budget, pid: i32, point: [f32; 2]) -> Option<CfObject> {
    let app = foreign_application(pid)?;
    budget.check(&app)?;
    let mut hit = ptr::null();
    // SAFETY: the application is retained and the out-pointer receives a +1 element.
    if unsafe { AXUIElementCopyElementAtPosition(app.0, point[0], point[1], &mut hit) } != 0 {
        return None;
    }
    let cur = bounded_element(hit)?;
    let mut owner = 0;
    if unsafe { AXUIElementGetPid(cur.0, &mut owner) } != 0 || owner != pid {
        return None;
    }
    Some(cur)
}

pub(crate) fn read(pid: i32, point: [f32; 2], for_frame: bool) -> Option<Reading> {
    let budget = Budget(Instant::now() + Duration::from_millis(80));
    let mut cur = hit_test(&budget, pid, point)?;
    let mut reading = Reading {
        secure: if for_frame {
            Some(scan_window(&budget, &cur).ok()?)
        } else {
            None
        },
        web: None,
        target: None,
    };
    for depth in 0..40 {
        budget.check(&cur)?;
        let role = copy_string(&cur, c"AXRole")?;
        if budget.secure(&cur, &role)? {
            if let Some(mask) = &reading.secure
                && !mask.0.contains(&budget.rect(&cur)?)
            {
                return None;
            }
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
    (Instant::now() < budget.0).then_some(reading)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unreadable_subroles_and_incomplete_scans_never_authorize_a_frame() {
        for role in ["AXTextField", "AXTextArea", "AXComboBox"] {
            assert_eq!(secure_role(role, || None), None);
            assert_eq!(
                secure_role(role, || Some("AXSecureTextField".into())),
                Some(true)
            );
        }
        assert!(!SecureMask(vec![]).confirmed_by(Err(IncompleteScan)));
        assert!(SecureMask(vec![]).confirmed_by(Ok(SecureMask(vec![]))));
    }

    #[test]
    fn scrolled_or_new_fields_invalidate_the_pre_capture_mask() {
        let before = SecureMask(vec![[10., 90., 120., 24.]]);
        assert!(!before.confirmed_by(Ok(SecureMask(vec![[10., 40., 120., 24.]]))));
        assert!(!SecureMask(vec![]).confirmed_by(Ok(before)));
    }
}
