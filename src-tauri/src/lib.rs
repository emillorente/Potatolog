use std::net::{IpAddr, Ipv4Addr};
use std::thread;
use std::time::Duration;

use potatolog::query;
use potatolog::web;

const DESKTOP_PORT: u16 = 8731;

fn start_embedded_server(
    listener: std::net::TcpListener,
    shutdown_rx: tokio::sync::oneshot::Receiver<()>,
) -> thread::JoinHandle<i32> {
    thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .build()
            .expect("tokio runtime");
        let result: Result<i32, std::io::Error> = rt.block_on(async {
            tokio::select! {
                _ = shutdown_rx => {
                    // Shutdown signal received
                    Ok(0)
                }
                result = web::serve_listener(listener, None, false) => {
                    if result.is_err() {
                        query::log_message("Embedded server stopped with an I/O error");
                    }
                    Ok(0)
                }
            }
        });
        rt.shutdown_timeout(Duration::from_secs(2));
        result.unwrap_or(1)
    })
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    query::set_exe_dir_as_cwd();
    query::log_message("Starting PotatoLog desktop");

    let bind_addr = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let listener = match web::bind_listener(bind_addr, DESKTOP_PORT) {
        Ok(l) => l,
        Err(_) => {
            // Fail closed: never let the window connect to a foreign process
            // that happens to own the configured port.
            query::log_message(&format!(
                "Embedded server failed to bind own listener on {bind_addr}:{DESKTOP_PORT}; aborting"
            ));
            return;
        }
    };
    query::log_message(&format!(
        "Embedded server bound on http://{bind_addr}:{DESKTOP_PORT}"
    ));

    let (shutdown_tx, shutdown_rx) = tokio::sync::oneshot::channel::<()>();

    let app = tauri::Builder::default()
        .build(tauri::generate_context!())
        .expect("error while building tauri application");

    let server_handle = start_embedded_server(listener, shutdown_rx);

    let mut shutdown_tx = Some(shutdown_tx);
    let exit_code = app.run_return(move |_app_handle, event| {
        if matches!(event, tauri::RunEvent::Exit) {
            if let Some(tx) = shutdown_tx.take() {
                let _ = tx.send(());
            }
        }
    });

    let _ = server_handle.join();

    if exit_code != 0 {
        std::process::exit(exit_code);
    }
}
