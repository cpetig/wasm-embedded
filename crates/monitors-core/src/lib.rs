//! Scalar facade over wohl's verified monitor engines.
//!
//! The same code is compiled twice:
//! * to wasm32 (via `monitors-wasm`) and from there AoT to Thumb-2 by synth, and
//! * natively for thumbv7em by rustc, as the reference the firmware compares against.
//!
//! Every entry point takes and returns plain integers so that the wasm boundary needs no
//! canonical-ABI lowering (no lists, records or strings): that is what lets synth link the
//! module straight into the firmware today. Results are bit masks (see the `A_*` constants).
#![no_std]

use wohl_alert::engine::{AlertDispatcher, DispatchAction};
use wohl_door::engine::{ContactConfig, DoorAlertType, DoorResult, DoorWatch};
use wohl_temp::engine::{TempAlertType, TemperatureMonitor, ZoneConfig};

/// Zone of the (single) temperature sensor: the MCU's internal sensor.
pub const TEMP_ZONE: u32 = 1;
/// Zone and contact id of the (simulated) door contact: the user button.
pub const DOOR_ZONE: u32 = 2;
pub const DOOR_CONTACT: u32 = 1;
/// Seconds the door may stay open before `A_DOOR_OPEN_TOO_LONG`.
pub const DOOR_MAX_OPEN_S: u32 = 10;

pub const A_FREEZE: u32 = 1 << 0;
pub const A_OVERHEAT: u32 = 1 << 1;
pub const A_RAPID_DROP: u32 = 1 << 2;
pub const A_RAPID_RISE: u32 = 1 << 3;
pub const A_DOOR_OPEN_TOO_LONG: u32 = 1 << 4;
pub const A_DOOR_OPENED_AT_NIGHT: u32 = 1 << 5;
/// Set when the alert dispatcher decided to actually *send* at least one of the alerts
/// (i.e. it was subscribed, not deduplicated and not rate limited).
pub const A_SENT: u32 = 1 << 8;
/// Returned by [`Monitors::configure`] when a table was full.
pub const E_CONFIG: u32 = 1 << 31;

/// Alert-type codes used for alert-dispatcher subscriptions (= bit index of the `A_*` mask).
const fn code(bit: u32) -> u8 {
    bit.trailing_zeros() as u8
}

pub struct Monitors {
    temp: TemperatureMonitor,
    door: DoorWatch,
    alert: AlertDispatcher,
}

impl Default for Monitors {
    fn default() -> Self {
        Self::new()
    }
}

impl Monitors {
    pub fn new() -> Self {
        Self { temp: TemperatureMonitor::new(), door: DoorWatch::new(), alert: AlertDispatcher::new() }
    }

    /// Thresholds in centidegrees Celsius; the door may stay open `door_max_open_s` seconds.
    /// The door "night" window is fixed to 22:00–06:00 (time is seconds since midnight, day 0).
    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32, door_max_open_s: u32) -> u32 {
        let mut ok = self.temp.register_zone(ZoneConfig {
            zone_id: TEMP_ZONE,
            freeze_threshold: freeze_cc,
            overheat_threshold: overheat_cc,
            rate_threshold: rate_cc,
            enabled: true,
        });
        ok &= self.door.register_contact(ContactConfig {
            contact_id: DOOR_CONTACT,
            zone_id: DOOR_ZONE,
            max_open_sec: door_max_open_s,
            night_start_hour: 22,
            night_end_hour: 6,
            enabled: true,
        });
        for bit in [A_FREEZE, A_OVERHEAT, A_RAPID_DROP, A_RAPID_RISE] {
            ok &= self.alert.subscribe(TEMP_ZONE, code(bit), 1);
        }
        for bit in [A_DOOR_OPEN_TOO_LONG, A_DOOR_OPENED_AT_NIGHT] {
            ok &= self.alert.subscribe(DOOR_ZONE, code(bit), 2);
        }
        if ok { 0 } else { E_CONFIG }
    }

    /// Feed one temperature reading (centidegrees) taken at `time_s`.
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        let res = self.temp.process_reading(TEMP_ZONE, value_cc, time_s as u64);
        let mut mask = 0;
        for a in &res.alerts[..res.alert_count as usize] {
            let bit = match a.alert_type {
                TempAlertType::Freeze => A_FREEZE,
                TempAlertType::Overheat => A_OVERHEAT,
                TempAlertType::RapidDrop => A_RAPID_DROP,
                TempAlertType::RapidRise => A_RAPID_RISE,
            };
            mask |= bit | self.dispatch(TEMP_ZONE, bit, time_s);
        }
        mask
    }

    /// The door contact changed state.
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        let res = self.door.process_event(DOOR_CONTACT, open, time_s as u64);
        self.door_mask(&res, time_s)
    }

    /// Periodic housekeeping: door timeouts and alert-dispatcher expiry.
    pub fn tick(&mut self, time_s: u32) -> u32 {
        let res = self.door.check_timeouts(time_s as u64);
        let mask = self.door_mask(&res, time_s);
        self.alert.clear_expired(time_s as u64);
        mask
    }

    fn door_mask(&mut self, res: &DoorResult, time_s: u32) -> u32 {
        let mut mask = 0;
        for a in &res.alerts[..res.alert_count as usize] {
            let bit = match a.alert_type {
                DoorAlertType::OpenTooLong => A_DOOR_OPEN_TOO_LONG,
                DoorAlertType::OpenedAtNight => A_DOOR_OPENED_AT_NIGHT,
            };
            mask |= bit | self.dispatch(a.zone_id, bit, time_s);
        }
        mask
    }

    fn dispatch(&mut self, zone: u32, bit: u32, time_s: u32) -> u32 {
        match self.alert.process_alert(zone, code(bit), time_s as u64).action {
            DispatchAction::Send => A_SENT,
            _ => 0,
        }
    }
}
