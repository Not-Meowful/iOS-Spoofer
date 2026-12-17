use std::ffi::{CStr, CString};
use std::fs;
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::os::raw::c_char;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use idevice::core_device_proxy::CoreDeviceProxy;
use idevice::dvt::location_simulation::LocationSimulationClient;
use idevice::dvt::remote_server::RemoteServerClient;
use idevice::lockdown::LockdownClient;
use idevice::pairing_file::PairingFile;
use idevice::provider::TcpProvider;
use idevice::remote_pairing::RpPairingFile;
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
    status: String,
}

enum PairingKind {
    RemotePairing(RpPairingFile),
    ClassicLockdown(PairingFile),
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
            host: "10.7.0.2".to_string(),
            lat: 0.0,
            lon: 0.0,
            jitter: true,
            active: false,
            status: "Idle • Tap map".to_string(),
        }))
    })
}

fn set_status(st: &Arc<Mutex<SpoofTarget>>, msg: impl Into<String>) {
    if let Ok(mut guard) = st.lock() {
        guard.status = msg.into();
    }
}

fn load_pairing(path: &str) -> Result<PairingKind, String> {
    let raw = fs::read_to_string(path).map_err(|e| format!("Pairing read failed: {e:?}"))?;
    let looks_like_rp = raw.contains("<key>public_key</key>") || raw.contains("<key>identifier</key>");

    if looks_like_rp {
        let rp = RpPairingFile::read_from_file(path)
            .map_err(|e| format!("RPPairing parse failed: {e:?}"))?;
        Ok(PairingKind::RemotePairing(rp))
    } else {
        let classic = PairingFile::read_from_file(path)
            .map_err(|e| format!("Classic pairing parse failed: {e:?}"))?;
        Ok(PairingKind::ClassicLockdown(classic))
    }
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
                    set_status(&st, format!("ERR: {e}"));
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
    set_status(&st, "Reading pairing file...");
    let pairing = load_pairing(pairing_path)?;

    let ip: IpAddr = host
        .parse()
        .map_err(|e| format!("Invalid VPN IP '{host}': {e}"))?;

    let socket_addr = SocketAddr::new(ip, 62078);
    set_status(&st, format!("Probing TCP {socket_addr}..."));
    let probe = tokio::task::spawn_blocking(move || {
        TcpStream::connect_timeout(&socket_addr, Duration::from_secs(5))
    })
    .await
    .map_err(|e| format!("Probe task failed: {e:?}"))?;

    if let Err(e) = probe {
        return Err(format!(
            "TCP {socket_addr} failed: {:?} - {e} (os {:?})",
            e.kind(),
            e.raw_os_error()
        )
        .into());
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    let mut rsd = match pairing {
        PairingKind::RemotePairing(_rp_file) => {
            set_status(&st, format!("RPPairing loaded • Tunnel {host}..."));
            // Uses idevice's RemotePairing tunnel stack to open an RSD stream over the tunnel
            let rsd_stream = idevice::remote_pairing::tunnel::connect_rsd_stream(ip, &_rp_file)
                .await
                .map_err(|e| format!("RPPairing tunnel failed: {e:?}"))?;

            set_status(&st, "RPPairing tunnel OK • RSD handshake...");
            tokio::time::timeout(Duration::from_secs(8), RsdHandshake::new(rsd_stream))
                .await
                .map_err(|_| "RSD handshake timed out".to_string())?
                .map_err(|e| format!("RSD handshake failed: {e:?}"))?
        }
        PairingKind::ClassicLockdown(pairing_file) => {
            let provider = TcpProvider {
                addr: ip,
                scope_id: None,
                pairing_file,
                label: "gps-spoofer".to_string(),
            };

            set_status(&st, format!("TCP OK • Lockdown {host}:62078..."));
            let mut lockdown = tokio::time::timeout(
                Duration::from_secs(8),
                LockdownClient::connect(&provider),
            )
            .await
            .map_err(|_| "LockdownClient::connect timed out")?
            .map_err(|e| format!("Lockdown connect failed: {e:?}"))?;

            set_status(&st, "Lockdown OK • Starting session...");
            lockdown
                .start_session(&provider.pairing_file)
                .await
                .map_err(|e| format!("Lockdown start_session failed: {e:?}"))?;

            set_status(&st, "Session OK • Starting CoreDeviceProxy...");
            let proxy = tokio::time::timeout(
                Duration::from_secs(8),
                CoreDeviceProxy::connect(&provider),
            )
            .await
            .map_err(|_| "CoreDeviceProxy::connect timed out")?
            .map_err(|e| format!("Session OK, CoreDeviceProxy failed: {e:?}"))?;

            set_status(&st, "Creating software tunnel...");
            let rsd_port = proxy.tunnel_info().server_rsd_port;
            let mut adapter = proxy
                .create_software_tunnel()
                .map_err(|e| format!("Software tunnel failed: {e:?}"))?
                .to_async_handle();

            set_status(&st, format!("RSD handshake (:{rsd_port})..."));
            let rsd_stream = tokio::time::timeout(Duration::from_secs(8), adapter.connect(rsd_port))
                .await
                .map_err(|_| format!("Timeout opening RSD port {rsd_port}"))?
                .map_err(|e| format!("RSD connect failed: {e:?}"))?;

            tokio::time::timeout(Duration::from_secs(8), RsdHandshake::new(rsd_stream))
                .await
                .map_err(|_| "RSD handshake timed out".to_string())?
                .map_err(|e| format!("RSD handshake failed: {e:?}"))?
        }
    };

    let dvt_service = rsd
        .services
        .get("com.apple.instruments.dtservicehub")
        .or_else(|| rsd.services.get("com.apple.instruments.remoteserver.DVTSecureSocketProxy"))
        .ok_or_else(|| {
            let mut keys: Vec<&str> = rsd.services.keys().map(|s| s.as_str()).collect();
            keys.sort();
            format!(
                "DVT missing (DDI not mounted?). {} services: {}",
                keys.len(),
                keys.into_iter().take(5).collect::<Vec<_>>().join(", ")
            )
        })?;
    let dvt_port = dvt_service.port;

    set_status(&st, format!("Opening DVT (:{dvt_port})..."));
    // Note: if your idevice version requires adapter.connect(dvt_port) instead of rsd.connect,
    // swap this connect call to match your RsdHandshake/tunnel adapter type.
    let dvt_stream = tokio::time::timeout(Duration::from_secs(8), rsd.connect(dvt_port))
        .await
        .map_err(|_| format!("Timeout opening DVT port {dvt_port}"))?
        .map_err(|e| format!("DVT connect failed: {e:?}"))?;

    set_status(&st, "Starting LocationSimulation...");
    let mut remote_server = RemoteServerClient::new(dvt_stream);
    let mut sim = tokio::time::timeout(
        Duration::from_secs(8),
        LocationSimulationClient::new(&mut remote_server),
    )
    .await
    .map_err(|_| "LocationSimulation init timed out".to_string())?
    .map_err(|e| format!("LocationSimulation init failed: {e:?}"))?;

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
            if !active {
                set_status(&st, "Idle • Real GPS Restored");
            }
            break;
        }

        let (j_lat, j_lon) = if jitter {
            let a = ((tick.wrapping_mul(1103515245).wrapping_add(12345)) % 1000) as f64 / 1000.0 - 0.5;
            let b = ((tick.wrapping_mul(214013).wrapping_add(2531011)) % 1000) as f64 / 1000.0 - 0.5;
            (a * 0.00001, b * 0.00001)
        } else {
            (0.0, 0.0)
        };
        tick = tick.wrapping_add(1);

        sim.set(lat + j_lat, lon + j_lon)
            .await
            .map_err(|e| format!("sim.set failed: {e:?}"))?;

        set_status(&st, format!("LIVE: {:.5}, {:.5} (#{tick})", lat, lon));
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
        guard.host = if h_str.is_empty() { "10.7.0.2".to_string() } else { h_str };
        guard.lat = lat;
        guard.lon = lon;
        guard.jitter = jitter;
        guard.active = true;
        guard.status = "Starting tunnel...".to_string();
    }

    CString::new("Starting tunnel...").unwrap().into_raw()
}

#[no_mangle]
pub extern "C" fn rs_clear_location() {
    if let Some(st) = STATE.get() {
        let mut guard = st.lock().unwrap();
        guard.active = false;
        guard.status = "Clearing GPS...".to_string();
    }
}

#[no_mangle]
pub extern "C" fn rs_get_status() -> *mut c_char {
    let msg = STATE
        .get()
        .and_then(|st| st.lock().ok().map(|g| g.status.clone()))
        .unwrap_or_else(|| "Idle • Tap map".to_string());
    CString::new(msg)
        .unwrap_or_else(|_| CString::new("ERR: invalid status string").unwrap())
        .into_raw()
}

#[no_mangle]
pub extern "C" fn rs_free_string(s: *mut c_char) {
    if !s.is_null() {
        unsafe {
            let _ = CString::from_raw(s);
        }
    }
}
