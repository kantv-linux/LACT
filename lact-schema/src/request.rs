use serde::{Deserialize, Serialize};

/// Read-only API requests. This tool never writes to the GPU or the system.
#[derive(Serialize, Deserialize, Debug, PartialEq)]
#[serde(tag = "command", content = "args", rename_all = "snake_case")]
pub enum Request<'a> {
    Ping,
    ListDevices,
    SystemInfo,
    DeviceInfo {
        id: &'a str,
        #[serde(skip_serializing_if = "Option::is_none")]
        include_api_info: Option<bool>,
    },
    DeviceApiInfo {
        id: &'a str,
    },
    DeviceStats {
        id: &'a str,
    },
    DisplaysInfo {
        id: &'a str,
    },
    DeviceClocksInfo {
        id: &'a str,
    },
    DevicePowerProfileModes {
        id: &'a str,
    },
    GetPowerStates {
        id: &'a str,
    },
    ProcessList {
        id: &'a str,
    },
    GenerateSnapshot,
}
