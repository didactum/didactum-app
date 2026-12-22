//! Native WebKit control bridge (macOS). Non-macOS targets return `Err("no window")`.

use serde_json::Value;

pub const PROBE_JS: &str = include_str!("probe.js");

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos {
    use std::ffi::{c_char, c_void, CStr, CString};

    use serde_json::Value;
    use tauri::Manager;
    use tokio::sync::oneshot;

    use super::PROBE_JS;

    extern "C" {
        fn didactum_control_install(wk: *mut c_void, probe_js: *const c_char);
        fn didactum_control_snapshot(
            wk: *mut c_void,
            x: f64,
            y: f64,
            w: f64,
            h: f64,
            max_edge: f64,
            ctx: *mut c_void,
            done: extern "C" fn(ctx: *mut c_void, png: *const u8, len: usize, err: *const c_char),
        );
        fn didactum_control_eval(
            wk: *mut c_void,
            frame: i32,
            command: *const c_char,
            args_json: *const c_char,
            ctx: *mut c_void,
            done: extern "C" fn(ctx: *mut c_void, json: *const c_char, err: *const c_char),
        );
        fn didactum_control_mouse(wk: *mut c_void, x: f64, y: f64, kind: i32) -> i32;
        fn didactum_control_key(wk: *mut c_void, key: *const c_char, modifiers: u32) -> i32;
        fn didactum_control_text(wk: *mut c_void, utf8: *const c_char) -> i32;
        fn didactum_control_real_input_age() -> f64;
        fn didactum_control_set_selftest_probe(probe_js: *const c_char);
        fn didactum_control_selftest(filter: *const c_char) -> i32;
    }

    extern "C" fn snapshot_done(ctx: *mut c_void, png: *const u8, len: usize, err: *const c_char) {
        let tx = unsafe { Box::from_raw(ctx as *mut oneshot::Sender<Result<Vec<u8>, String>>) };
        let res = if !err.is_null() {
            let msg = unsafe { CStr::from_ptr(err) }
                .to_string_lossy()
                .into_owned();
            Err(msg)
        } else if png.is_null() || len == 0 {
            Err("empty snapshot".to_string())
        } else {
            let bytes = unsafe { std::slice::from_raw_parts(png, len) }.to_vec();
            Ok(bytes)
        };
        let _ = tx.send(res);
    }

    extern "C" fn eval_done(ctx: *mut c_void, json: *const c_char, err: *const c_char) {
        let tx = unsafe { Box::from_raw(ctx as *mut oneshot::Sender<Result<Value, String>>) };
        let res = if !err.is_null() {
            let msg = unsafe { CStr::from_ptr(err) }
                .to_string_lossy()
                .into_owned();
            Err(msg)
        } else if json.is_null() {
            Ok(Value::Null)
        } else {
            let raw = unsafe { CStr::from_ptr(json) }.to_string_lossy();
            serde_json::from_str(&raw).map_err(|e| format!("invalid probe JSON: {e}"))
        };
        let _ = tx.send(res);
    }

    fn main_webview_window(app: &tauri::AppHandle) -> Result<tauri::WebviewWindow, String> {
        app.get_webview_window("main")
            .ok_or_else(|| "no window".to_string())
    }

    pub fn install(app: &tauri::AppHandle) -> Result<(), String> {
        let probe = CString::new(PROBE_JS).map_err(|e| format!("probe CString: {e}"))?;
        let handle = app.clone();
        app.run_on_main_thread(move || {
            if let Ok(win) = main_webview_window(&handle) {
                let _ = win.with_webview(move |pw| {
                    let wk = pw.inner();
                    unsafe {
                        didactum_control_install(wk, probe.as_ptr());
                    }
                });
            }
        })
        .map_err(|e| format!("run_on_main_thread failed: {e}"))
    }

    pub async fn snapshot(
        app: &tauri::AppHandle,
        rect: Option<(f64, f64, f64, f64)>,
        max_edge: f64,
    ) -> Result<Vec<u8>, String> {
        let (x, y, w, h) = rect.unwrap_or((0.0, 0.0, 0.0, 0.0));
        let (tx, rx) = oneshot::channel::<Result<Vec<u8>, String>>();
        let handle = app.clone();
        let dispatch_res = app.run_on_main_thread(move || {
            let win = match main_webview_window(&handle) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = win.with_webview(move |pw| {
                let wk = pw.inner();
                let ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
                unsafe {
                    didactum_control_snapshot(wk, x, y, w, h, max_edge, ctx, snapshot_done);
                }
            });
        });
        if let Err(e) = dispatch_res {
            return Err(format!("run_on_main_thread failed: {e}"));
        }
        rx.await
            .map_err(|_| "snapshot channel closed".to_string())?
    }

    pub async fn eval(
        app: &tauri::AppHandle,
        frame: i32,
        command: &str,
        args: Value,
    ) -> Result<Value, String> {
        let cmd_c = CString::new(command).map_err(|e| format!("command CString: {e}"))?;
        let args_str = serde_json::to_string(&args).map_err(|e| format!("args JSON: {e}"))?;
        let args_c = CString::new(args_str).map_err(|e| format!("args CString: {e}"))?;
        let (tx, rx) = oneshot::channel::<Result<Value, String>>();
        let handle = app.clone();
        let dispatch_res = app.run_on_main_thread(move || {
            let win = match main_webview_window(&handle) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = win.with_webview(move |pw| {
                let wk = pw.inner();
                let ctx = Box::into_raw(Box::new(tx)) as *mut c_void;
                unsafe {
                    didactum_control_eval(
                        wk,
                        frame,
                        cmd_c.as_ptr(),
                        args_c.as_ptr(),
                        ctx,
                        eval_done,
                    );
                }
            });
        });
        if let Err(e) = dispatch_res {
            return Err(format!("run_on_main_thread failed: {e}"));
        }
        super::await_eval_result(rx, command, super::eval_timeout(command, &args)).await
    }

    pub async fn mouse(app: &tauri::AppHandle, x: f64, y: f64, kind: i32) -> Result<(), String> {
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let win = match main_webview_window(&handle) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = win.with_webview(move |pw| {
                let wk = pw.inner();
                let rc = unsafe { didactum_control_mouse(wk, x, y, kind) };
                let res = if rc == 0 {
                    Ok(())
                } else {
                    Err(format!("mouse dispatch failed (rc={rc})"))
                };
                let _ = tx.send(res);
            });
        })
        .map_err(|e| format!("run_on_main_thread failed: {e}"))?;
        rx.await.map_err(|_| "mouse channel closed".to_string())?
    }

    pub async fn key(app: &tauri::AppHandle, key: &str, modifiers: u32) -> Result<(), String> {
        let key_c = CString::new(key).map_err(|e| format!("key CString: {e}"))?;
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let win = match main_webview_window(&handle) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = win.with_webview(move |pw| {
                let wk = pw.inner();
                let rc = unsafe { didactum_control_key(wk, key_c.as_ptr(), modifiers) };
                let res = if rc == 0 {
                    Ok(())
                } else {
                    Err(format!("key dispatch failed (rc={rc})"))
                };
                let _ = tx.send(res);
            });
        })
        .map_err(|e| format!("run_on_main_thread failed: {e}"))?;
        rx.await.map_err(|_| "key channel closed".to_string())?
    }

    pub async fn text(app: &tauri::AppHandle, utf8: &str) -> Result<(), String> {
        let text_c = CString::new(utf8).map_err(|e| format!("text CString: {e}"))?;
        let (tx, rx) = oneshot::channel::<Result<(), String>>();
        let handle = app.clone();
        app.run_on_main_thread(move || {
            let win = match main_webview_window(&handle) {
                Ok(w) => w,
                Err(e) => {
                    let _ = tx.send(Err(e));
                    return;
                }
            };
            let _ = win.with_webview(move |pw| {
                let wk = pw.inner();
                let rc = unsafe { didactum_control_text(wk, text_c.as_ptr()) };
                let res = if rc == 0 {
                    Ok(())
                } else {
                    Err(format!("text dispatch failed (rc={rc})"))
                };
                let _ = tx.send(res);
            });
        })
        .map_err(|e| format!("run_on_main_thread failed: {e}"))?;
        rx.await.map_err(|_| "text channel closed".to_string())?
    }

    pub fn real_input_age() -> f64 {
        unsafe { didactum_control_real_input_age() }
    }

    pub fn selftest(filter: Option<&str>) -> i32 {
        let Ok(probe_c) = CString::new(PROBE_JS) else {
            return 1;
        };
        let filter_c = filter.and_then(|f| CString::new(f).ok());
        unsafe {
            didactum_control_set_selftest_probe(probe_c.as_ptr());
            let ptr = filter_c.as_ref().map_or(std::ptr::null(), |c| c.as_ptr());
            didactum_control_selftest(ptr)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod macos {
    use serde_json::Value;

    pub fn install(_app: &tauri::AppHandle) -> Result<(), String> {
        Err("no window".to_string())
    }

    pub async fn snapshot(
        _app: &tauri::AppHandle,
        _rect: Option<(f64, f64, f64, f64)>,
        _max_edge: f64,
    ) -> Result<Vec<u8>, String> {
        Err("no window".to_string())
    }

    pub async fn eval(
        _app: &tauri::AppHandle,
        _frame: i32,
        _command: &str,
        _args: Value,
    ) -> Result<Value, String> {
        Err("no window".to_string())
    }

    pub async fn mouse(_app: &tauri::AppHandle, _x: f64, _y: f64, _kind: i32) -> Result<(), String> {
        Err("no window".to_string())
    }

    pub async fn key(_app: &tauri::AppHandle, _key: &str, _modifiers: u32) -> Result<(), String> {
        Err("no window".to_string())
    }

    pub async fn text(_app: &tauri::AppHandle, _utf8: &str) -> Result<(), String> {
        Err("no window".to_string())
    }

    pub fn real_input_age() -> f64 {
        1e9
    }

    pub fn selftest(_filter: Option<&str>) -> i32 {
        0
    }
}

pub fn install(app: &tauri::AppHandle) -> Result<(), String> {
    macos::install(app)
}

pub async fn snapshot(
    app: &tauri::AppHandle,
    rect: Option<(f64, f64, f64, f64)>,
    max_edge: f64,
) -> Result<Vec<u8>, String> {
    macos::snapshot(app, rect, max_edge).await
}

pub async fn eval(
    app: &tauri::AppHandle,
    frame: i32,
    command: &str,
    args: Value,
) -> Result<Value, String> {
    macos::eval(app, frame, command, args).await
}

pub(crate) fn eval_timeout(command: &str, args: &Value) -> std::time::Duration {
    if command == "settle" {
        let cap_ms = args
            .get("cap_ms")
            .and_then(Value::as_u64)
            .unwrap_or(2000)
            .clamp(50, 10_000);
        std::time::Duration::from_millis(cap_ms + 500)
    } else {
        std::time::Duration::from_secs(5)
    }
}

pub(crate) async fn await_eval_result(
    rx: tokio::sync::oneshot::Receiver<Result<Value, String>>,
    command: &str,
    limit: std::time::Duration,
) -> Result<Value, String> {
    match tokio::time::timeout(limit, rx).await {
        Ok(Ok(res)) => res,
        Ok(Err(_)) => Err("eval channel closed".to_string()),
        Err(_) => Err(format!("eval '{command}' timed out")),
    }
}

pub async fn mouse(app: &tauri::AppHandle, x: f64, y: f64, kind: i32) -> Result<(), String> {
    macos::mouse(app, x, y, kind).await
}

pub async fn key(app: &tauri::AppHandle, key: &str, modifiers: u32) -> Result<(), String> {
    macos::key(app, key, modifiers).await
}

pub async fn text(app: &tauri::AppHandle, utf8: &str) -> Result<(), String> {
    macos::text(app, utf8).await
}

pub fn real_input_age() -> f64 {
    macos::real_input_age()
}

pub fn selftest(filter: Option<&str>) -> i32 {
    macos::selftest(filter)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::time::Duration;

    #[tokio::test]
    async fn eval_timeout_returns_error_instead_of_hanging() {
        assert_eq!(
            eval_timeout("settle", &json!({ "cap_ms": 2000 })),
            Duration::from_millis(2500)
        );
        assert_eq!(eval_timeout("outline", &json!({})), Duration::from_secs(5));

        let (_tx, rx) = tokio::sync::oneshot::channel::<Result<Value, String>>();
        let err = await_eval_result(rx, "settle", Duration::from_millis(20))
            .await
            .expect_err("stalled eval must time out with an error");
        assert!(err.contains("timed out"), "unexpected error: {err}");
    }
}
