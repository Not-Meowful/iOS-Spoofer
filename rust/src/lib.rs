use std::ffi::{CStr, CString};
use std::net::IpAddr;
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::dvt::location_simulation::LocationSimulationClient;
use idevice::dvt::remote_server::RemoteServerClient;
use idevice::pairing_file::PairingFile;
use idevice::provider::TcpProvider;
use idevice::rsd::RsdHandshake;
use idevice::IdeviceService;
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
            loop {
                let (active, pairing_path, host) = {
                    let guard = st.lock().unwrap();
                    (guard.active, guard.pairing_path.clone(), guard.host.clone())
                };

                if !active || pairing_path.is_empty() {
                    tokio::time::sleep(Duration::from_millis(500)).await;
                    continue;
                }

                if let Err(e) = run_session(&pairing_path, &host, st.clone()).await {
                    eprintln!("[GPS Spoofer] Session error: {e}");
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
            }
        });
        true
    });
}

async fn run_session(
    pairing_path: &str,
    host: &str,
    st: Arc<Mutex<SpoofTarget>>,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let pairing_file = PairingFile::read_from_file(pairing_path)?;
    let ip: IpAddr = host.parse()?;

let provider = TcpProvider {
        addr: ip,
        scope_id: None,
        pairing_file,
        label: "gps-spoofer".to_string(),
    };

    let proxy = CoreDeviceProxy::connect(&provider).await?;
    let rsd_port = proxy.tunnel_info().server_rsd_port;
    let mut adapter = proxy.create_software_tunnel()?.to_async_handle();

    let rsd_stream = adapter.connect(rsd_port).await?;
    let mut rsd = RsdHandshake::new(rsd_stream).await?;

    let dvt_service = rsd
        .services
        .get("com.apple.instruments.dtservicehub")
        .or_else(|| rsd.services.get("com.apple.instruments.remoteserver.DVTSecureSocketProxy"))
        .ok_or("DVT service not found in RSD")?;
    let dvt_stream = adapter.connect(dvt_service.port).await?;

    let mut remote_server = RemoteServerClient::new(dvt_stream);
    let mut sim = LocationSimulationClient::new(&mut remote_server).await?;

    let mut tick: u64 = 0;
    loop {
        let (active, req_path, req_host, lat, lon, jitter) = {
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

        if !active || req_path != pairing_path || req_host != host {
            let _ = sim.clear().await;
            break;
        }

        // Deterministic lightweight pseudo-jitter (~0.6m) so GPS isn't dead-static
        let (j_lat, j_lon) = if jitter {
            let a = ((tick.wrapping_mul(1103515245).wrapping_add(12345)) % 1000) as f64 / 1000.0 - 0.5;
            let b = ((tick.wrapping_mul(214013).wrapping_add(2531011)) % 1000) as f64 / 1000.0 - 0.5;
            (a * 0.00001, b * 0.00001)
        } else {
            (0.0, 0.0)
        };
        tick = tick.wrapping_add(1);

        sim.set(lat + j_lat, lon + j_lon).await?;
        tokio::time::sleep(Duration::from_millis(900)).await;
    }

    Ok(())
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

    if pairing_path.is_null() || host.is_null() {
        return CString::new("ERR: Invalid path or host pointer")
            .unwrap()
            .into_raw();
    }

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
