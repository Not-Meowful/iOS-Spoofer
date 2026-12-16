use std::ffi::{CStr, CString};
use std::net::{IpAddr, SocketAddr};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::dvt::location_simulation::LocationSimulation;
use idevice::dvt::remote_server::RemoteServer;
use idevice::pairing_file::IdevicePairingFile;
use idevice::rsd::RsdHandshake;
use idevice::IdeviceSocket;
use tokio::net::TcpStream;
use tokio::runtime::Runtime;

struct SpoofTarget {
    pairing_path: String,
    host: String,
    lat: f64,
    lon: f64,
    jitter: bool,
    active: bool,
}

static RUNTIME: OnceLock<Runtime> = OnceLock::new();
static STATE: OnceLock<Arc<Mutex<SpoofTarget>>> = OnceLock::new();
static WORKER_STARTED: OnceLock<bool> = OnceLock::new();

fn runtime() -> &'static Runtime {
    RUNTIME.get_or_init(|| Runtime::new().expect("Failed to create Tokio runtime"))
}

fn state() -> &'static Arc<Mutex<SpoofTarget>> {
    STATE.get_or_init(|| {
        Arc::new(Mutex::new(SpoofTarget {
            pairing_path: String::new(),
            host: "10.7.0.1".to_string(),
            lat: 0.0,
            lon: 0.0,
            jitter: true,
            active: false,
        }))
    })
}

fn ensure_worker() {
    WORKER_STARTED.get_or_init(|| {
        let st = state().clone();
        runtime().spawn(async move {
            let mut active_sim: Option<LocationSimulation<'static>> = None;
            let mut tick: u64 = 0;

            loop {
                tokio::time::sleep(Duration::from_millis(900)).await;
                tick = tick.wrapping_add(1);

                let (active, pairing_path, host, lat, lon, jitter) = {
                    let guard = st.lock().unwrap();
                    (
                        guard.active,
                        guard.pairing_path.clone(),
                        guard.host.clone(),
                        guard.lat,
                        guard.lon,
                        guard.jitter,
                    )
                };

                if !active {
                    if let Some(mut sim) = active_sim.take() {
                        let _ = sim.clear().await;
                    }
                    continue;
                }

                // Connect tunnel if not already open
                if active_sim.is_none() {
                    match connect_location_sim(&pairing_path, &host).await {
                        Ok(sim) => active_sim = Some(sim),
                        Err(e) => {
                            eprintln!("[GPS Spoofer] Tunnel error: {e}");
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            continue;
                        }
                    }
                }

                // Deterministic lightweight pseudo-jitter (~0.6m) so GPS isn't suspiciously frozen
                let (j_lat, j_lon) = if jitter {
                    let a = ((tick * 1103515245 + 12345) % 1000) as f64 / 1000.0 - 0.5;
                    let b = ((tick * 214013 + 2531011) % 1000) as f64 / 1000.0 - 0.5;
                    (a * 0.00001, b * 0.00001)
                } else {
                    (0.0, 0.0)
                };

                if let Some(sim) = active_sim.as_mut() {
                    if sim.set(lat + j_lat, lon + j_lon).await.is_err() {
                        // Drop broken session so next loop reconnects cleanly
                        active_sim = None;
                    }
                }
            }
        });
        true
    });
}

async fn connect_location_sim(
    pairing_path: &str,
    host: &str,
) -> Result<LocationSimulation<'static>, Box<dyn std::error::Error + Send + Sync>> {
    let pairing = IdevicePairingFile::read_from_file(pairing_path)?;
    let ip: IpAddr = host.parse()?;
    let addr = SocketAddr::new(ip, 62078);

    let stream = TcpStream::connect(addr).await?;
    let socket: Box<dyn IdeviceSocket> = Box::new(stream);

    let proxy = CoreDeviceProxy::connect(socket, pairing).await?;
    let rsd_port = proxy.handshake.server_rsd_port;
    let adapter = proxy.create_software_tunnel()?;
    let adapter = Box::leak(Box::new(adapter));

    let rsd_stream = adapter.connect(rsd_port).await?;
    let mut rsd = RsdHandshake::new(rsd_stream).await?;

    let dvt_service = rsd
        .services
        .get("com.apple.instruments.dtservicehub")
        .ok_or("dtservicehub service not found in RSD")?;
    let dvt_stream = adapter.connect(dvt_service.port).await?;

    let remote_server = Box::leak(Box::new(RemoteServer::new(dvt_stream)));
    let sim = LocationSimulation::new(remote_server).await?;
    Ok(sim)
}

#[no_mangle]
pub extern "C" fn rs_set_location(
    pairing_path: *const c_char,
    host: *const c_char,
    lat: f64,
    lon: f64,
    jitter: bool,
) -> *mut c_char {
    ensure_worker();

    let p_str = unsafe { CStr::from_ptr(pairing_path) }.to_string_lossy().into_owned();
    let h_str = unsafe { CStr::from_ptr(host) }.to_string_lossy().into_owned();

    if p_str.is_empty() {
        return CString::new("ERR: Import your pairing file in Settings first!")
            .unwrap()
            .into_raw();
    }

    {
        let mut guard = state().lock().unwrap();
        guard.pairing_path = p_str;
        guard.host = if h_str.is_empty() { "10.7.0.1".to_string() } else { h_str };
        guard.lat = lat;
        guard.lon = lon;
        guard.jitter = jitter;
        guard.active = true;
    }

    CString::new("OK").unwrap().into_raw()
}

#[no_mangle]
pub extern "C" fn rs_clear_location() {
    if let Some(st) = STATE.get() {
        let mut guard = st.lock().unwrap();
        guard.active = false;
    }
}

#[no_mangle]
pub extern "C" fn rs_free_string(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            let _ = CString::from_raw(s);
        }
    }
}
