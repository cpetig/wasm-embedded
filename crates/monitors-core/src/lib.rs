//! Scalar facade over wohl's verified monitor engines.
//!
//! The code is split along the seams of the component build:
//! * [`TempPart`], [`DoorPart`] and [`AlertPart`] each wrap one wohl engine. They become the
//!   leaf components `temp`, `door` and `alert`.
//! * [`Hub`] is the stateless glue: it configures the parts, turns their results into alert bit
//!   masks and hands every alert to the dispatcher. It is generic over [`Parts`], so the same code
//!   runs natively ([`Local`]) and in the hub component, where every [`Parts`] method is a
//!   component import.
//!
//! Every function takes and returns plain integers, so the WIT interfaces between the components
//! are scalar and the canonical ABI needs no memory copies or allocation.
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
const TEMP_ALERTS: u32 = A_FREEZE | A_OVERHEAT | A_RAPID_DROP | A_RAPID_RISE;
const DOOR_ALERTS: u32 = A_DOOR_OPEN_TOO_LONG | A_DOOR_OPENED_AT_NIGHT;
/// Set when the alert dispatcher decided to actually *send* at least one of the alerts
/// (i.e. it was subscribed, not deduplicated and not rate limited).
pub const A_SENT: u32 = 1 << 8;
/// Returned by [`Hub::configure`] when a table was full.
pub const E_CONFIG: u32 = 1 << 31;

/// Alert-type code used for dispatcher subscriptions: the bit index of the `A_*` mask.
const fn code(bit: u32) -> u8 {
    bit.trailing_zeros() as u8
}

/// wohl-temp, reduced to one zone and an alert mask.
pub struct TempPart(TemperatureMonitor);

impl Default for TempPart {
    fn default() -> Self {
        Self(TemperatureMonitor::new())
    }
}

impl TempPart {
    /// Thresholds in centidegrees Celsius.
    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> bool {
        self.0.register_zone(ZoneConfig {
            zone_id: TEMP_ZONE,
            freeze_threshold: freeze_cc,
            overheat_threshold: overheat_cc,
            rate_threshold: rate_cc,
            enabled: true,
        })
    }

    /// One reading (centidegrees) at `time_s`; returns the raised `A_*` alerts.
    pub fn reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        let res = self.0.process_reading(TEMP_ZONE, value_cc, time_s as u64);
        let mut mask = 0;
        for a in &res.alerts[..res.alert_count as usize] {
            mask |= match a.alert_type {
                TempAlertType::Freeze => A_FREEZE,
                TempAlertType::Overheat => A_OVERHEAT,
                TempAlertType::RapidDrop => A_RAPID_DROP,
                TempAlertType::RapidRise => A_RAPID_RISE,
            };
        }
        mask
    }
}

/// wohl-door, reduced to one contact and an alert mask.
pub struct DoorPart(DoorWatch);

impl Default for DoorPart {
    fn default() -> Self {
        Self(DoorWatch::new())
    }
}

impl DoorPart {
    /// The door may stay open `max_open_s` seconds; the night window is fixed to 22:00–06:00
    /// (time is seconds since midnight, day 0).
    pub fn configure(&mut self, max_open_s: u32) -> bool {
        self.0.register_contact(ContactConfig {
            contact_id: DOOR_CONTACT,
            zone_id: DOOR_ZONE,
            max_open_sec: max_open_s,
            night_start_hour: 22,
            night_end_hour: 6,
            enabled: true,
        })
    }

    /// The door contact changed state.
    pub fn event(&mut self, open: bool, time_s: u32) -> u32 {
        mask(&self.0.process_event(DOOR_CONTACT, open, time_s as u64))
    }

    /// Door-open timeouts.
    pub fn check_timeouts(&mut self, time_s: u32) -> u32 {
        mask(&self.0.check_timeouts(time_s as u64))
    }
}

fn mask(res: &DoorResult) -> u32 {
    let mut mask = 0;
    for a in &res.alerts[..res.alert_count as usize] {
        mask |= match a.alert_type {
            DoorAlertType::OpenTooLong => A_DOOR_OPEN_TOO_LONG,
            DoorAlertType::OpenedAtNight => A_DOOR_OPENED_AT_NIGHT,
        };
    }
    mask
}

/// wohl-alert's dispatcher (subscriptions, deduplication, rate limiting).
pub struct AlertPart(AlertDispatcher);

impl Default for AlertPart {
    fn default() -> Self {
        Self(AlertDispatcher::new())
    }
}

impl AlertPart {
    pub fn subscribe(&mut self, zone: u32, alert_type: u8, channel: u8) -> bool {
        self.0.subscribe(zone, alert_type, channel)
    }

    /// Returns `true` when the alert is to be sent.
    pub fn dispatch(&mut self, zone: u32, alert_type: u8, time_s: u32) -> bool {
        matches!(self.0.process_alert(zone, alert_type, time_s as u64).action, DispatchAction::Send)
    }

    pub fn clear_expired(&mut self, time_s: u32) {
        self.0.clear_expired(time_s as u64)
    }
}

/// What the hub needs from the three parts. Natively this is [`Local`]; in the hub component
/// every method is an import, resolved by wac and fused away by meld.
pub trait Parts {
    fn temp_configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32) -> bool;
    fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32;
    fn door_configure(&mut self, max_open_s: u32) -> bool;
    fn door_event(&mut self, open: bool, time_s: u32) -> u32;
    fn door_check_timeouts(&mut self, time_s: u32) -> u32;
    fn alert_subscribe(&mut self, zone: u32, alert_type: u8, channel: u8) -> bool;
    fn alert_dispatch(&mut self, zone: u32, alert_type: u8, time_s: u32) -> bool;
    fn alert_clear_expired(&mut self, time_s: u32);
}

/// The three parts in one struct: the native reference.
#[derive(Default)]
pub struct Local {
    pub temp: TempPart,
    pub door: DoorPart,
    pub alert: AlertPart,
}

impl Parts for Local {
    fn temp_configure(&mut self, f: i32, o: i32, r: i32) -> bool {
        self.temp.configure(f, o, r)
    }
    fn temp_reading(&mut self, v: i32, t: u32) -> u32 {
        self.temp.reading(v, t)
    }
    fn door_configure(&mut self, m: u32) -> bool {
        self.door.configure(m)
    }
    fn door_event(&mut self, open: bool, t: u32) -> u32 {
        self.door.event(open, t)
    }
    fn door_check_timeouts(&mut self, t: u32) -> u32 {
        self.door.check_timeouts(t)
    }
    fn alert_subscribe(&mut self, z: u32, a: u8, c: u8) -> bool {
        self.alert.subscribe(z, a, c)
    }
    fn alert_dispatch(&mut self, z: u32, a: u8, t: u32) -> bool {
        self.alert.dispatch(z, a, t)
    }
    fn alert_clear_expired(&mut self, t: u32) {
        self.alert.clear_expired(t)
    }
}

/// The glue between the parts. It holds no state of its own.
#[derive(Default)]
pub struct Hub<P: Parts>(pub P);

/// The native reference the firmware compares the wasm engines against.
pub type Monitors = Hub<Local>;

impl<P: Parts> Hub<P> {
    /// Thresholds in centidegrees Celsius; the door may stay open `door_max_open_s` seconds.
    /// Returns 0 or [`E_CONFIG`].
    pub fn configure(&mut self, freeze_cc: i32, overheat_cc: i32, rate_cc: i32, door_max_open_s: u32) -> u32 {
        let mut ok = self.0.temp_configure(freeze_cc, overheat_cc, rate_cc);
        ok &= self.0.door_configure(door_max_open_s);
        for bit in [A_FREEZE, A_OVERHEAT, A_RAPID_DROP, A_RAPID_RISE] {
            ok &= self.0.alert_subscribe(TEMP_ZONE, code(bit), 1);
        }
        for bit in [A_DOOR_OPEN_TOO_LONG, A_DOOR_OPENED_AT_NIGHT] {
            ok &= self.0.alert_subscribe(DOOR_ZONE, code(bit), 2);
        }
        if ok { 0 } else { E_CONFIG }
    }

    /// Feed one temperature reading (centidegrees) taken at `time_s`.
    pub fn temp_reading(&mut self, value_cc: i32, time_s: u32) -> u32 {
        let alerts = self.0.temp_reading(value_cc, time_s) & TEMP_ALERTS;
        self.dispatch(TEMP_ZONE, alerts, time_s)
    }

    /// The door contact changed state.
    pub fn door_event(&mut self, open: bool, time_s: u32) -> u32 {
        let alerts = self.0.door_event(open, time_s) & DOOR_ALERTS;
        self.dispatch(DOOR_ZONE, alerts, time_s)
    }

    /// Periodic housekeeping: door timeouts and alert-dispatcher expiry.
    pub fn tick(&mut self, time_s: u32) -> u32 {
        let alerts = self.0.door_check_timeouts(time_s) & DOOR_ALERTS;
        let mask = self.dispatch(DOOR_ZONE, alerts, time_s);
        self.0.alert_clear_expired(time_s);
        mask
    }

    /// Hands every alert in `alerts` to the dispatcher, lowest bit first.
    fn dispatch(&mut self, zone: u32, alerts: u32, time_s: u32) -> u32 {
        let mut mask = alerts;
        let mut rest = alerts;
        while rest != 0 {
            let bit = rest & rest.wrapping_neg();
            rest &= !bit;
            if self.0.alert_dispatch(zone, code(bit), time_s) {
                mask |= A_SENT;
            }
        }
        mask
    }
}

impl Monitors {
    pub fn new() -> Self {
        Self::default()
    }
}
