//! Wall-clock deadline for one plugin export call.
//!
//! Wasmtime's fuel only bounds how much the guest runs, not how long it waits: a plugin that
//! loops between two host imports (`timers.now`, `prefs.get`) never uses much fuel. The host
//! therefore re-arms the store's epoch deadline before every call, and a watchdog thread per call
//! flags the store and increments the engine epoch when the call overruns its wall-clock budget.
//! The epoch is shared by every plugin store of the engine, so a store's epoch callback (set in
//! `instantiate_component`) only interrupts when its own flag is set; other stores carry on. The
//! guest stops with a trap, which is reported as a timeout. The thread is cancelled as soon as the
//! call returns.

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::RecvTimeoutError;
use std::time::{Duration, Instant};

use wasmtime::Engine;

use super::{kebab_case, short_iface_name, ComponentInstanceHandle, WireError, WireResult};

/// Shared accounting for the deadline currently guarding this thread's guest call.
#[derive(Clone)]
struct ActiveBudget {
    remaining_ms: Arc<AtomicU64>,
    paused: Arc<AtomicBool>,
}

thread_local! {
    static ACTIVE_BUDGET: RefCell<Option<ActiveBudget>> = const { RefCell::new(None) };
}

/// Remaining wall-clock budget of the active plugin call on this thread, if any.
/// Host I/O (such as `net.send` and `timers.sleep`) clamps its own timeout to this budget so a
/// single slow host import cannot outlive the call's deadline.
pub(crate) fn remaining_call_budget() -> Option<Duration> {
    ACTIVE_BUDGET.with(|slot| {
        slot.borrow()
            .as_ref()
            .map(|b| Duration::from_millis(b.remaining_ms.load(Ordering::SeqCst)))
    })
}

/// Pauses the current thread's execution deadline while the host is blocked waiting for the user
/// to answer a modal `ui.alert` / `ui.confirm` / `ui.prompt` / `ui.popup-menu`.
pub(crate) fn while_waiting_for_user<R>(f: impl FnOnce() -> R) -> R {
    struct Resume(Option<(Arc<AtomicBool>, bool)>);
    impl Drop for Resume {
        fn drop(&mut self) {
            if let Some((flag, prev)) = self.0.take() {
                flag.store(prev, Ordering::SeqCst);
            }
        }
    }
    let state = ACTIVE_BUDGET.with(|slot| {
        slot.borrow().as_ref().map(|b| {
            let prev = b.paused.swap(true, Ordering::SeqCst);
            (Arc::clone(&b.paused), prev)
        })
    });
    let _resume = Resume(state);
    f()
}

impl ComponentInstanceHandle {
    /// Invokes an exported component function with a wall-clock deadline (`deadline_ms`).
    pub fn call_export_within(
        &mut self,
        iface: &str,
        func_name: &str,
        args: &[serde_json::Value],
        engine: &Engine,
        deadline_ms: u64,
    ) -> WireResult {
        struct RestoreBudget(Option<ActiveBudget>);
        impl Drop for RestoreBudget {
            fn drop(&mut self) {
                let prev = self.0.take();
                ACTIVE_BUDGET.with(|slot| *slot.borrow_mut() = prev);
            }
        }

        let (cancel_tx, cancel_rx) = std::sync::mpsc::channel::<()>();
        let passed = Arc::clone(&self.store.data().deadline_passed);
        let remaining_ms = Arc::new(AtomicU64::new(deadline_ms));
        let paused = Arc::new(AtomicBool::new(false));
        let watchdog_passed = Arc::clone(&passed);
        let watchdog_remaining = Arc::clone(&remaining_ms);
        let watchdog_paused = Arc::clone(&paused);
        let watchdog_engine = engine.clone();
        let watchdog = std::thread::Builder::new()
            .name("zn-plugin-deadline".to_owned())
            .spawn(move || {
                let mut left = deadline_ms;
                let mut last = Instant::now();
                loop {
                    let is_paused = watchdog_paused.load(Ordering::SeqCst);
                    let step = if is_paused {
                        Duration::from_millis(50)
                    } else if left == 0 {
                        Duration::from_millis(50)
                    } else {
                        Duration::from_millis(left.min(25))
                    };
                    match cancel_rx.recv_timeout(step) {
                        Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                        Err(RecvTimeoutError::Timeout) => {}
                    }
                    let now = Instant::now();
                    let elapsed = now.saturating_duration_since(last).as_millis() as u64;
                    last = now;
                    if watchdog_paused.load(Ordering::SeqCst) {
                        continue;
                    }
                    left = left.saturating_sub(elapsed.max(1));
                    watchdog_remaining.store(left, Ordering::SeqCst);
                    if left == 0 {
                        watchdog_passed.store(true, Ordering::SeqCst);
                        watchdog_engine.increment_epoch();
                    }
                }
            });

        let _restore = RestoreBudget(ACTIVE_BUDGET.with(|slot| {
            slot.borrow_mut().replace(ActiveBudget {
                remaining_ms: Arc::clone(&remaining_ms),
                paused: Arc::clone(&paused),
            })
        }));
        let result = self.call_export(iface, func_name, args);
        drop(_restore);
        drop(cancel_tx);
        if let Ok(watchdog) = watchdog {
            let _ = watchdog.join();
        }
        if passed.swap(false, Ordering::SeqCst)
            && matches!(result, WireResult::Err(WireError::Trap { .. }))
        {
            return WireResult::Err(WireError::Timeout {
                ms: deadline_ms,
                phase: format!("{}.{}", short_iface_name(iface), kebab_case(func_name)),
            });
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::{Duration, Instant};

    use serde_json::Value;
    use wasm_encoder::{
        BlockType, CodeSection, CustomSection, ExportKind, ExportSection, Function,
        FunctionSection, Instruction as I, Module, TypeSection,
    };
    use wasmtime::component::Component;
    use wit_component::{ComponentEncoder, StringEncoding, metadata};
    use wit_parser::{Resolve, UnresolvedPackageGroup};

    use super::super::{
        ComponentImportDispatcher, ComponentImportError, SandboxPolicy, WasmSandboxEngine,
        WireError, WireResult,
    };

    const IFACE: &str = "test:spin/spinner@0.1.0";

    struct NoImports;

    impl ComponentImportDispatcher for NoImports {
        fn call_import(
            &self,
            _plugin_id: &str,
            _iface: &str,
            _func: &str,
            _args: &[Value],
        ) -> Result<Value, ComponentImportError> {
            Err(ComponentImportError::unavailable("no imports"))
        }
    }

    /// A component whose `spin` never returns and whose `ping` returns at once.
    fn spinner(engine: &WasmSandboxEngine) -> Component {
        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse(
            "spin.wit",
            "package test:spin@0.1.0;\ninterface spinner { spin: func(); ping: func(); }\nworld w { export spinner; }\n",
        )
        .unwrap();
        let package = resolve.push_group(group).unwrap();
        let world = resolve.select_world(&[package], Some("w")).unwrap();
        let types_section =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).unwrap();

        let mut module = Module::new();
        let mut types = TypeSection::new();
        types.ty().function([], []);
        module.section(&types);
        let mut functions = FunctionSection::new();
        functions.function(0);
        functions.function(0);
        module.section(&functions);
        let mut exports = ExportSection::new();
        exports.export(&format!("{IFACE}#spin"), ExportKind::Func, 0);
        exports.export(&format!("{IFACE}#ping"), ExportKind::Func, 1);
        module.section(&exports);
        let mut code = CodeSection::new();
        let mut spin = Function::new([]);
        spin.instruction(&I::Loop(BlockType::Empty));
        spin.instruction(&I::Br(0));
        spin.instruction(&I::End);
        spin.instruction(&I::End);
        code.function(&spin);
        let mut ping = Function::new([]);
        ping.instruction(&I::End);
        code.function(&ping);
        module.section(&code);
        module.section(&CustomSection {
            name: "component-type:w".into(),
            data: types_section.as_slice().into(),
        });

        let bytes = ComponentEncoder::default()
            .module(&module.finish())
            .unwrap()
            .validate(true)
            .encode()
            .unwrap();
        Component::new(engine.engine(), &bytes).unwrap()
    }

    #[test]
    fn one_plugins_timeout_does_not_stop_another_plugins_call() {
        let engine = WasmSandboxEngine::new().unwrap();
        let comp = spinner(&engine);
        let policy = SandboxPolicy {
            fuel_limit: u64::MAX,
            ..SandboxPolicy::default()
        };
        let start = |id: &str| {
            engine
                .instantiate_component(id, &comp, policy.clone(), Arc::new(NoImports))
                .unwrap()
        };
        let (mut patient, mut hasty) = (start("patient"), start("hasty"));
        let other = engine.clone();
        let long_call = std::thread::spawn(move || {
            let started = Instant::now();
            let result = patient.call_export_within(IFACE, "spin", &[], other.engine(), 1_000);
            (result, started.elapsed())
        });
        let short = hasty.call_export_within(IFACE, "spin", &[], engine.engine(), 100);
        assert!(
            matches!(short, WireResult::Err(WireError::Timeout { ms: 100, .. })),
            "{short:?}"
        );
        let (long, ran) = long_call.join().unwrap();
        assert!(
            matches!(long, WireResult::Err(WireError::Timeout { ms: 1_000, .. })),
            "{long:?}"
        );
        assert!(ran >= Duration::from_millis(900), "stopped early: {ran:?}");
    }

    #[test]
    fn a_document_instance_is_stopped_by_its_own_deadline_only() {
        let engine = WasmSandboxEngine::for_document_formats().unwrap();
        let comp = spinner(&engine);
        let (pre, ids) = engine.pre_instantiate("reader", &comp).unwrap();
        let start = || {
            engine
                .instantiate_raw("reader", &pre, ids.clone(), 1 << 20, Arc::new(NoImports))
                .unwrap()
        };
        let (mut hasty, hasty_instance) = start();
        let (mut patient, patient_instance) = start();
        // Another document's clock runs before this one makes its first call.
        for _ in 0..3 {
            engine.increment_epoch();
        }
        macro_rules! export {
            ($store:ident, $instance:ident, $name:literal) => {{
                let iface = $instance.get_export_index(&mut $store, None, IFACE).unwrap();
                let index = $instance
                    .get_export_index(&mut $store, Some(&iface), $name)
                    .unwrap();
                $instance
                    .get_func(&mut $store, index)
                    .unwrap()
                    .typed::<(), ()>(&$store)
                    .unwrap()
            }};
        }
        let ping = export!(patient, patient_instance, "ping");
        ping.call(&mut patient, ()).expect("ticks of another call");

        patient.set_epoch_deadline(1_000_000);
        hasty.set_epoch_deadline(3);
        let spin = export!(hasty, hasty_instance, "spin");
        let done = Arc::new(AtomicBool::new(false));
        let clock = std::thread::spawn({
            let (done, engine) = (done.clone(), engine.clone());
            move || {
                while !done.load(Ordering::SeqCst) {
                    std::thread::sleep(Duration::from_millis(5));
                    engine.increment_epoch();
                }
            }
        });
        let stopped = spin.call(&mut hasty, ());
        done.store(true, Ordering::SeqCst);
        clock.join().unwrap();
        assert_eq!(
            stopped.unwrap_err().downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::Interrupt)
        );
        ping.call(&mut patient, ()).expect("its own deadline has not passed");
    }

    #[test]
    fn waiting_for_user_pauses_the_execution_deadline() {
        let engine = WasmSandboxEngine::new().unwrap();
        let mut resolve = Resolve::new();
        let group = UnresolvedPackageGroup::parse(
            "wait.wit",
            "package test:wait@0.1.0;\n\
             interface host { prompt: func(); }\n\
             interface guest { ask: func(); }\n\
             world w { import host; export guest; }\n",
        )
        .unwrap();
        let package = resolve.push_group(group).unwrap();
        let world = resolve.select_world(&[package], Some("w")).unwrap();
        let types_section =
            metadata::encode(&resolve, world, StringEncoding::UTF8, None, false).unwrap();

        let mut module = Module::new();
        let mut types = TypeSection::new();
        types.ty().function([], []);
        module.section(&types);
        let mut imports = wasm_encoder::ImportSection::new();
        imports.import(
            "test:wait/host@0.1.0",
            "prompt",
            wasm_encoder::EntityType::Function(0),
        );
        module.section(&imports);
        let mut functions = FunctionSection::new();
        functions.function(0);
        module.section(&functions);
        let mut exports = ExportSection::new();
        exports.export("test:wait/guest@0.1.0#ask", ExportKind::Func, 1);
        module.section(&exports);
        let mut code = CodeSection::new();
        let mut ask = Function::new([]);
        ask.instruction(&I::Call(0));
        ask.instruction(&I::Loop(BlockType::Empty));
        ask.instruction(&I::End);
        ask.instruction(&I::End);
        code.function(&ask);
        module.section(&code);
        module.section(&CustomSection {
            name: "component-type:w".into(),
            data: types_section.as_slice().into(),
        });

        let bytes = ComponentEncoder::default()
            .module(&module.finish())
            .unwrap()
            .validate(true)
            .encode()
            .unwrap();
        let comp = Component::new(engine.engine(), &bytes).unwrap();

        struct SlowPrompt;
        impl ComponentImportDispatcher for SlowPrompt {
            fn call_import(
                &self,
                _plugin_id: &str,
                _iface: &str,
                _func: &str,
                _args: &[Value],
            ) -> Result<Value, ComponentImportError> {
                assert!(super::super::remaining_call_budget().is_some());
                super::super::while_waiting_for_user(|| {
                    std::thread::sleep(Duration::from_millis(180));
                });
                Ok(Value::Null)
            }
        }

        let mut handle = engine
            .instantiate_component("p", &comp, SandboxPolicy::default(), Arc::new(SlowPrompt))
            .unwrap();
        let res = handle.call_export_within("test:wait/guest@0.1.0", "ask", &[], engine.engine(), 80);
        assert!(matches!(res, WireResult::Ok(_)), "user wait must not time out: {res:?}");
    }
}
