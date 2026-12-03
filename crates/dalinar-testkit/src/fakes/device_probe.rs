//! A Device Probe describing an arbitrary Host, changeable while running.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use dalinar::devices::{DeviceProbe, HostSnapshot, ProbeError, ProcessMemory};

#[derive(Clone)]
pub struct FakeDeviceProbe {
    host: Arc<Mutex<Result<HostSnapshot, String>>>,
    /// VRAM held per Host process, per Device (18). A pid that is absent
    /// here has *no reading* — not a reading of zero.
    process_memory: Arc<Mutex<BTreeMap<u32, BTreeMap<String, u64>>>>,
    /// The Host's network addresses (STD-7); none by default.
    lan: Arc<Mutex<Vec<std::net::IpAddr>>>,
}

impl FakeDeviceProbe {
    pub fn new(host: HostSnapshot) -> Self {
        Self {
            host: Arc::new(Mutex::new(Ok(host))),
            process_memory: Arc::default(),
            lan: Arc::default(),
        }
    }

    /// Replace the whole Host description.
    pub fn set(&self, host: HostSnapshot) {
        *self.host.lock().unwrap() = Ok(host);
    }

    /// Change the Host description in place (e.g. raise VRAM used).
    pub fn update(&self, f: impl FnOnce(&mut HostSnapshot)) {
        if let Ok(h) = self.host.lock().unwrap().as_mut() {
            f(h);
        }
    }

    /// Make every later probe fail with `message`.
    pub fn fail(&self, message: &str) {
        *self.host.lock().unwrap() = Err(message.to_owned());
    }

    /// The Host's network addresses, as Access offers them (STD-7).
    pub fn set_lan_addresses(&self, ips: Vec<std::net::IpAddr>) {
        *self.lan.lock().unwrap() = ips;
    }

    /// The Host process `pid` now holds `bytes` of VRAM on Device
    /// `device_id` (18).
    pub fn set_process_memory(&self, pid: u32, device_id: &str, bytes: u64) {
        self.process_memory
            .lock()
            .unwrap()
            .entry(pid)
            .or_default()
            .insert(device_id.to_owned(), bytes);
    }
}

impl DeviceProbe for FakeDeviceProbe {
    fn snapshot(&self) -> Result<HostSnapshot, ProbeError> {
        self.host.lock().unwrap().clone().map_err(ProbeError)
    }

    fn lan_addresses(&self) -> Vec<std::net::IpAddr> {
        self.lan.lock().unwrap().clone()
    }

    fn memory_used_by(&self, pids: &[u32]) -> ProcessMemory {
        let table = self.process_memory.lock().unwrap();
        let known: Vec<&BTreeMap<String, u64>> = pids.iter().filter_map(|p| table.get(p)).collect();
        if known.is_empty() {
            // Nothing readable about these processes: absence, not zero.
            return ProcessMemory::default();
        }
        let mut vram_by_device: BTreeMap<String, u64> = BTreeMap::new();
        for per_device in known {
            for (device, bytes) in per_device {
                *vram_by_device.entry(device.clone()).or_insert(0) += bytes;
            }
        }
        ProcessMemory {
            vram_total_bytes: Some(vram_by_device.values().sum()),
            vram_by_device,
        }
    }
}
