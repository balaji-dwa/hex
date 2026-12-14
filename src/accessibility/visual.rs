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

#[derive(Default)]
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
        (w > 0. && h > 0. && [x, y, w, h].into_iter().all(f64::is_finite)).then_some([x, y, w, h])
    }
    fn secure(&self, el: &CfObject, role: &str, reading: &mut Reading) -> bool {
        if !secure_role(role, || {
            self.check(el)?;
            copy_string(el, c"AXSubrole")
        }) {
            return false;
        }
        reading.target = None;
        if let Some(rect) = self.rect(el)
            && !reading.secure.contains(&rect)
        {
            reading.secure.push(rect);
        }
        true
    }
}

fn secure_role(role: &str, subrole: impl FnOnce() -> Option<String>) -> bool {
    role == "AXSecureTextField"
        || (matches!(role, "AXTextField" | "AXTextArea" | "AXComboBox")
            && subrole().as_deref() == Some("AXSecureTextField"))
}

fn hit_test(budget: &Budget, app: &CfObject, pid: i32, point: [f32; 2]) -> Option<CfObject> {
    budget.check(app)?;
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

pub(crate) fn read(pid: i32, point: [f32; 2]) -> Reading {
    let mut reading = Reading::default();
    if pid <= 0 {
        return reading;
    }
    let budget = Budget(Instant::now() + Duration::from_millis(60));
    let Some(app) = foreign_application(pid) else {
        return reading;
    };
    let mut hit = hit_test(&budget, &app, pid, point);
    let mut sensitive = false;
    if budget.check(&app).is_some()
        && let Some(focus) = copy_element(&app, c"AXFocusedUIElement")
        && budget.check(&focus).is_some()
        && let Some(role) = copy_string(&focus, c"AXRole")
    {
        sensitive = budget.secure(&focus, &role, &mut reading);
    }
    for depth in 0..40 {
        let Some(cur) = hit else { break };
        if budget.check(&cur).is_none() {
            break;
        }
        let role = copy_string(&cur, c"AXRole").unwrap_or_default();
        sensitive |= budget.secure(&cur, &role, &mut reading);
        if depth == 0 && !sensitive && !role.is_empty() && budget.check(&cur).is_some() {
            let label = copy_string(&cur, c"AXTitle")
                .or_else(|| {
                    budget.check(&cur)?;
                    copy_string(&cur, c"AXDescription")
                })
                .unwrap_or_default();
            reading.target = Some((role.clone(), label));
        }
        if role == "AXWebArea" {
            if !sensitive
                && let Some(rect) = budget.rect(&cur)
                && budget.check(&cur).is_some()
            {
                reading.web = copy_url(&cur, c"AXURL").map(|url| (rect, url));
            }
            break;
        }
        if role == "AXWindow" || budget.check(&cur).is_none() {
            break;
        }
        hit = copy_element(&cur, c"AXParent");
    }
    reading
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_roles_do_not_require_subrole_support() {
        assert!(secure_role("AXSecureTextField", || unreachable!()));
        for role in ["AXTextField", "AXTextArea", "AXComboBox"] {
            assert!(!secure_role(role, || None));
            assert!(!secure_role(role, || Some(String::new())));
            assert!(secure_role(role, || Some("AXSecureTextField".into())));
        }
        assert!(!secure_role("AXButton", || unreachable!()));
    }

    #[test]
    fn unmapped_surface_has_no_ax_metadata() {
        let reading = read(0, [0., 0.]);
        assert!(reading.target.is_none() && reading.web.is_none() && reading.secure.is_empty());
    }
}
