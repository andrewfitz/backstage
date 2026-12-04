use super::trace;
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{DISP_E_MEMBERNOTFOUND, E_NOTIMPL, HWND};
use windows::Win32::System::Com::IDispatch;
use windows::Win32::System::Variant::{VARIANT, VT_DISPATCH, VT_I4};
use windows::Win32::UI::Accessibility::{
    AccessibleChildren, AccessibleObjectFromWindow, IAccessible, ROLE_SYSTEM_PUSHBUTTON,
    WindowFromAccessibleObject,
};
use windows::Win32::UI::Controls::STATE_SYSTEM_UNAVAILABLE;
use windows::Win32::UI::WindowsAndMessaging::{CHILDID_SELF, OBJID_CLIENT};
use windows::core::{BSTR, Interface};

const MAX_NODES: usize = 64;
const MAX_CHILDREN: i32 = 24;
const MAX_DEPTH: usize = 8;

struct ReadBudget<F> {
    deadline: Instant,
    check_scope: F,
}

impl<F: Fn() -> Result<()>> ReadBudget<F> {
    fn read<T>(&self, call: impl FnOnce() -> windows::core::Result<T>) -> Result<T> {
        (self.check_scope)()?;
        ensure!(
            Instant::now() < self.deadline,
            "Flutter MSAA query deadline expired"
        );
        let value = call()?;
        ensure!(
            Instant::now() < self.deadline,
            "Flutter MSAA query deadline expired"
        );
        Ok(value)
    }
}

fn optional_text(value: windows::core::Result<BSTR>) -> windows::core::Result<BSTR> {
    match value {
        Err(error) if matches!(error.code(), DISP_E_MEMBERNOTFOUND | E_NOTIMPL) => Ok(BSTR::new()),
        _ => value,
    }
}

fn numeric(value: &VARIANT) -> Result<i32> {
    ensure!(value.vt() == VT_I4, "expected an integer MSAA variant");
    Ok(i32::try_from(value)?)
}

pub(super) fn inspect_flutter_view(
    view: HWND,
    check_scope: impl Fn() -> Result<()>,
) -> Result<Value> {
    // The protected outer operator also terminates this probe on its case deadline
    // if a provider blocks inside a call. The walk itself has no retries.
    let budget = ReadBudget {
        deadline: Instant::now() + Duration::from_secs(3),
        check_scope,
    };
    let root = trace("flutter-msaa-client", view, || {
        let mut object = None::<IAccessible>;
        budget.read(|| unsafe {
            AccessibleObjectFromWindow(
                view,
                OBJID_CLIENT.0 as u32,
                &IAccessible::IID,
                std::ptr::from_mut(&mut object).cast(),
            )
        })?;
        object.context("Flutter OBJID_CLIENT returned no IAccessible object")
    })?;
    trace("flutter-msaa-tree", view, || scan(view, root, &budget))
}

fn scan(
    view: HWND,
    root: IAccessible,
    budget: &ReadBudget<impl Fn() -> Result<()>>,
) -> Result<Value> {
    let mut nodes = vec![(root, VARIANT::from(CHILDID_SELF as i32), 0)];
    let mut count = 0;
    let mut increment = Vec::new();
    let mut counter = Vec::new();
    while let Some((object, id, depth)) = nodes.pop() {
        count += 1;
        ensure!(
            count <= MAX_NODES && depth <= MAX_DEPTH,
            "Flutter MSAA tree exceeds scan bounds"
        );
        let full_object = numeric(&id)? == CHILDID_SELF as i32;
        if full_object {
            let mut native_window = HWND::default();
            budget.read(|| unsafe {
                WindowFromAccessibleObject(&object, Some(&mut native_window))
            })?;
            ensure!(
                native_window == view,
                "Flutter MSAA object belongs to a different HWND"
            );
        }

        let name = budget.read(|| optional_text(unsafe { object.get_accName(&id) }))?;
        let candidates = match name.to_string().as_str() {
            "Increment" => Some(&mut increment),
            "Counter: 0" => Some(&mut counter),
            _ => None,
        };
        if let Some(candidates) = candidates {
            let role = numeric(&budget.read(|| unsafe { object.get_accRole(&id) })?)? as u32;
            let state = numeric(&budget.read(|| unsafe { object.get_accState(&id) })?)? as u32;
            let action =
                budget.read(|| optional_text(unsafe { object.get_accDefaultAction(&id) }))?;
            let action_name =
                (!action.is_empty() && action.len() <= 64).then(|| action.to_string());
            candidates.push(json!({
                "role": role, "pushButton": role == ROLE_SYSTEM_PUSHBUTTON,
                "enabled": state & STATE_SYSTEM_UNAVAILABLE.0 == 0, "state": state,
                "hasDefaultAction": !action.is_empty(), "defaultAction": action_name,
            }));
        }

        if full_object {
            let children = budget.read(|| unsafe { object.accChildCount() })?;
            ensure!(
                (0..=MAX_CHILDREN).contains(&children),
                "Flutter MSAA container exceeds child bound"
            );
            if children == 0 {
                continue;
            }
            let mut entries = vec![VARIANT::default(); children as usize];
            let mut obtained = 0;
            budget
                .read(|| unsafe { AccessibleChildren(&object, 0, &mut entries, &mut obtained) })?;
            ensure!(
                obtained == children,
                "Flutter MSAA child count changed during scan"
            );
            for entry in entries {
                match entry.vt() {
                    VT_DISPATCH => {
                        let dispatch = IDispatch::try_from(&entry)?;
                        let child = budget.read(|| dispatch.cast::<IAccessible>())?;
                        nodes.push((child, VARIANT::from(CHILDID_SELF as i32), depth + 1));
                    }
                    VT_I4 => {
                        ensure!(numeric(&entry)? > 0, "invalid simple MSAA child ID");
                        nodes.push((object.clone(), entry, depth + 1));
                    }
                    _ => bail!("unexpected Flutter MSAA child type"),
                }
            }
        }
    }
    (budget.check_scope)()?;
    let status = match (increment.as_slice(), counter.as_slice()) {
        ([button], [_])
            if button["pushButton"] == true
                && button["enabled"] == true
                && button["hasDefaultAction"] == true =>
        {
            "exact-candidate"
        }
        ([], _) => "increment-absent",
        ([_], []) => "baseline-counter-absent",
        ([_], [_]) => "increment-not-actionable",
        _ => "ambiguous",
    };
    Ok(
        json!({"status": status, "view": view.0 as usize, "visited": count, "increment": increment, "freshCounter": counter}),
    )
}
