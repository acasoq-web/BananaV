//! Windows native-panel extension used by some OFX plug-ins. The host gives
//! each interact its effect handle, creates and sizes its child window, and
//! delivers parameter-change notifications synchronously from `update`.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use bv_ofx_sys::names::*;
use bv_ofx_sys::{OfxInteractHandle, OfxPluginEntryPoint, OfxPropertySetHandle, OfxStatus};

use crate::instance::Instance;
use crate::props::{PropSet, SetKind};

#[repr(C)]
pub(crate) struct Suite {
    get_properties: unsafe extern "C" fn(OfxInteractHandle, *mut OfxPropertySetHandle) -> OfxStatus,
    update: unsafe extern "C" fn(OfxInteractHandle) -> OfxStatus,
}

unsafe extern "C" fn get_properties(
    handle: OfxInteractHandle,
    out: *mut OfxPropertySetHandle,
) -> OfxStatus {
    let Some(interact) = (unsafe { NativeHandle::from_handle(handle) }) else {
        return kOfxStatErrBadHandle;
    };
    if out.is_null() {
        return kOfxStatErrValue;
    }
    unsafe { *out = interact.props.handle() };
    kOfxStatOK
}

unsafe extern "C" fn update(handle: OfxInteractHandle) -> OfxStatus {
    let Some(interact) = (unsafe { NativeHandle::from_handle(handle) }) else {
        return kOfxStatErrBadHandle;
    };
    interact.collect_changes();
    kOfxStatOK
}

pub(crate) static SUITE: Suite = Suite {
    get_properties,
    update,
};

#[derive(Debug)]
struct NativeHandle {
    magic: u64,
    props: PropSet,
    instance: Weak<Instance>,
    time: AtomicU64,
    updating: AtomicBool,
    changes: Mutex<Vec<String>>,
}

impl NativeHandle {
    unsafe fn from_handle<'a>(handle: OfxInteractHandle) -> Option<&'a Self> {
        if handle.is_null() {
            return None;
        }
        let value = unsafe { &*handle.cast::<Self>() };
        (value.magic == u64::from_le_bytes(*b"bvOFXhwd")).then_some(value)
    }

    fn collect_changes(&self) {
        if self.updating.swap(true, Ordering::AcqRel) {
            return;
        }
        if let Some(instance) = self.instance.upgrade() {
            let names =
                instance.native_panel_changes(f64::from_bits(self.time.load(Ordering::Relaxed)));
            self.changes
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extend(names);
        }
        self.updating.store(false, Ordering::Release);
    }
}

/// A plug-in's native panel. Drop it before destroying its parent window.
#[derive(Debug)]
pub struct HwndInteract {
    instance: Arc<Instance>,
    entry: OfxPluginEntryPoint,
    handle: Box<NativeHandle>,
    created: bool,
    window_created: bool,
    size: (i32, i32),
    _ui_thread: std::marker::PhantomData<std::rc::Rc<()>>,
}

impl HwndInteract {
    /// Opens the panel as a child of `parent`.
    ///
    /// # Safety
    /// `parent` must be a live HWND on this thread, and remain alive until
    /// the returned panel is dropped on the same thread.
    pub unsafe fn open(
        instance: Arc<Instance>,
        parent: *mut c_void,
        time: f64,
    ) -> Result<Self, String> {
        if parent.is_null() {
            return Err("The native panel has no parent window".into());
        }
        instance.set_native_panel_time(time);
        let entry = instance
            .hwnd_entry()
            .ok_or("The plug-in has no native panel")?;
        let props = PropSet::new(SetKind::Interact);
        props.set_ptr(kOfxPropEffectInstance, instance.effect().handle().cast());
        props.define_ptr(kOfxPropInstanceData, Some(1));
        let handle = Box::new(NativeHandle {
            magic: u64::from_le_bytes(*b"bvOFXhwd"),
            props,
            instance: Arc::downgrade(&instance),
            time: AtomicU64::new(time.to_bits()),
            updating: AtomicBool::new(false),
            changes: Mutex::new(Vec::new()),
        });
        let mut panel = Self {
            instance,
            entry,
            handle,
            created: false,
            window_created: false,
            size: (600, 500),
            _ui_thread: std::marker::PhantomData,
        };
        panel.call_ok(kOfxActionDescribe, None, None)?;
        panel.call_ok(kOfxActionCreateInstance, None, None)?;
        panel.created = true;
        let args = PropSet::new(SetKind::Arguments);
        args.set_ptr(c"OfxHWndInteractPropParent", parent);
        let out = PropSet::new(SetKind::Arguments);
        out.define_int(c"OfxHWndInteractPropMinSize", Some(2), &[0, 0]);
        out.define_int(c"OfxHWndInteractPropPrefferedSize", Some(2), &[0, 0]);
        panel.window_created = true;
        panel.call_required(
            c"OfxHWndInteractActionCreateWindow",
            Some(&args),
            Some(&out),
        )?;
        let dimension = |name, i| out.int(name, i).unwrap_or(0).max(0);
        let width = dimension(c"OfxHWndInteractPropPrefferedSize", 0)
            .max(dimension(c"OfxHWndInteractPropMinSize", 0));
        let height = dimension(c"OfxHWndInteractPropPrefferedSize", 1)
            .max(dimension(c"OfxHWndInteractPropMinSize", 1));
        if width > 0 && height > 0 {
            panel.size = (width, height);
        }
        panel.call_required(c"OfxHWndInteractActionShowWindow", None, None)?;
        Ok(panel)
    }

    pub fn size(&self) -> (i32, i32) {
        self.size
    }

    pub fn set_time(&self, time: f64) {
        self.handle.time.store(time.to_bits(), Ordering::Relaxed);
        self.instance.set_native_panel_time(time);
    }

    pub fn take_changes(&self) -> Vec<String> {
        self.handle.collect_changes();
        let mut changes = self
            .handle
            .changes
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut result = std::mem::take(&mut *changes);
        result.sort();
        result.dedup();
        result
    }

    pub fn resize(&self, width: i32, height: i32) -> Result<(), String> {
        let args = PropSet::new(SetKind::Arguments);
        args.set_int(
            c"OfxHWndInteractPropLocation",
            &[0, 0, width.max(1), height.max(1)],
        );
        self.call_required(c"OfxHWndInteractActionMoveWindow", Some(&args), None)
    }

    fn call(&self, action: &CStr, args: Option<&PropSet>, out: Option<&PropSet>) -> OfxStatus {
        unsafe {
            crate::guard::entry(
                self.instance.plugin().binary(),
                self.entry,
                action,
                (&*self.handle as *const NativeHandle).cast(),
                args.map_or(std::ptr::null_mut(), PropSet::handle),
                out.map_or(std::ptr::null_mut(), PropSet::handle),
            )
        }
    }

    fn call_ok(
        &self,
        action: &CStr,
        args: Option<&PropSet>,
        out: Option<&PropSet>,
    ) -> Result<(), String> {
        let status = self.call(action, args, out);
        if crate::plugin::succeeded(status) {
            Ok(())
        } else {
            Err(format!(
                "{} failed (OFX status {status})",
                action.to_string_lossy()
            ))
        }
    }

    fn call_required(
        &self,
        action: &CStr,
        args: Option<&PropSet>,
        out: Option<&PropSet>,
    ) -> Result<(), String> {
        let status = self.call(action, args, out);
        if status == kOfxStatOK {
            Ok(())
        } else {
            Err(format!(
                "{} failed (OFX status {status})",
                action.to_string_lossy()
            ))
        }
    }
}

impl Drop for HwndInteract {
    fn drop(&mut self) {
        if self.window_created {
            if let Err(error) = self.call_ok(c"OfxHWndInteractActionDisposeWindow", None, None) {
                eprintln!("{error}");
            }
        }
        if self.created {
            if let Err(error) = self.call_ok(kOfxActionDestroyInstance, None, None) {
                eprintln!("{error}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Binary, Context, Setup, Value};
    use bv_ofx_sys::OfxPropertySetHandle;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DISPOSED: AtomicUsize = AtomicUsize::new(0);
    static DESTROYED: AtomicUsize = AtomicUsize::new(0);

    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetDesktopWindow() -> *mut c_void;
    }

    unsafe extern "C" fn panel_entry(
        action: *const std::ffi::c_char,
        handle: *const c_void,
        _input: OfxPropertySetHandle,
        output: OfxPropertySetHandle,
    ) -> OfxStatus {
        let action = unsafe { CStr::from_ptr(action) };
        let handle = handle as OfxInteractHandle;
        if action == c"OfxHWndInteractActionDisposeWindow" {
            DISPOSED.fetch_add(1, Ordering::Relaxed);
        } else if action == kOfxActionDestroyInstance {
            DESTROYED.fetch_add(1, Ordering::Relaxed);
        } else if action == c"OfxHWndInteractActionCreateWindow" {
            let out = unsafe { PropSet::from_handle(output) }.unwrap();
            out.set_int(c"OfxHWndInteractPropPrefferedSize", &[640, 480]);
        } else if action == c"OfxHWndInteractActionMoveWindow" {
            let mut props = std::ptr::null_mut();
            assert_eq!(
                unsafe { (SUITE.get_properties)(handle, &mut props) },
                kOfxStatOK
            );
            let interact = unsafe { NativeHandle::from_handle(handle) }.unwrap();
            let instance = interact.instance.upgrade().unwrap();
            assert_eq!(
                unsafe { PropSet::from_handle(props) }
                    .unwrap()
                    .ptr(kOfxPropEffectInstance, 0),
                Some(instance.effect().handle().cast())
            );
            let amount = instance.params().get("amount").unwrap();
            assert_eq!(
                unsafe {
                    (crate::param::parameter_suite().param_set_value)(amount.handle(), 0.25f64)
                },
                kOfxStatOK
            );
            assert_eq!(unsafe { (SUITE.update)(handle) }, kOfxStatOK);
            assert!(
                interact
                    .changes
                    .lock()
                    .unwrap()
                    .contains(&"amount".to_string())
            );
        }
        kOfxStatOK
    }

    fn instance() -> Arc<Instance> {
        let binary = Binary::built_in(
            "native-panel-test",
            bv_ofx_testplug::OfxGetNumberOfPlugins,
            bv_ofx_testplug::OfxGetPlugin,
            None,
        );
        let (plugins, failures) = binary.plugins().unwrap();
        assert!(failures.is_empty());
        let plugin = plugins
            .iter()
            .find(|p| p.info.identifier == "org.bananav.test.Invert")
            .unwrap();
        let instance = Arc::new(
            Instance::new(
                plugin,
                Context::Filter,
                &Setup {
                    frame_rate: 30.0,
                    duration: 100.0,
                    size: (640.0, 480.0),
                    pixel_aspect: 1.0,
                    interactive: true,
                },
            )
            .unwrap(),
        );
        instance.effect().props.set_ptr(
            c"OfxImageEffectPluginPropHWndInteractV1",
            panel_entry as *const c_void,
        );
        instance
    }

    #[test]
    fn native_panel_updates_are_synchronous_and_instance_scoped() {
        let first = instance();
        let second = instance();
        let desktop = unsafe { GetDesktopWindow() };
        let panel = unsafe { HwndInteract::open(Arc::clone(&first), desktop, 0.0) }.unwrap();
        let other = unsafe { HwndInteract::open(Arc::clone(&second), desktop, 0.0) }.unwrap();
        assert_eq!(panel.size(), (640, 480));
        panel.resize(640, 480).unwrap();
        assert_eq!(panel.take_changes(), ["amount"]);
        assert!(other.take_changes().is_empty());
        assert_eq!(
            first.params().get("amount").unwrap().animation().value,
            Value::Num(vec![0.25])
        );
        assert_eq!(
            second.params().get("amount").unwrap().animation().value,
            Value::Num(vec![1.0])
        );
        drop(panel);
        assert_eq!(DISPOSED.load(Ordering::Relaxed), 1);
        assert_eq!(DESTROYED.load(Ordering::Relaxed), 1);
        other.resize(640, 480).unwrap();
        assert_eq!(other.take_changes(), ["amount"]);
        drop(other);
        assert_eq!(DISPOSED.load(Ordering::Relaxed), 2);
        assert_eq!(DESTROYED.load(Ordering::Relaxed), 2);
    }

}
