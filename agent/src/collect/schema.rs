//! Wire-compatible telemetry payload structures and two-decimal float rounding
//! shared across all RustProbe agent platform collectors.

use serde::{Serialize, Serializer};
pub use wire_codec::telemetry::{RouteInfo, ServiceStatus, UnlockInfo};

/// Scale factor used for two-decimal-place telemetry rounding.
const HUNDREDTHS: f64 = 100.0;

#[inline]
pub fn round2(raw: f32) -> f64 {
    round2_f64(f64::from(raw))
}

#[inline]
pub fn round2_f64(raw: f64) -> f64 {
    match raw.is_finite() {
        true => (raw * HUNDREDTHS).round() / HUNDREDTHS,
        false => 0.0,
    }
}

fn ser_f64_2dp<S: Serializer>(val: &f64, ser: S) -> Result<S::Ok, S::Error> {
    ser.serialize_f64(round2_f64(*val))
}

fn ser_opt_f64_2dp<S: Serializer>(val: &Option<f64>, ser: S) -> Result<S::Ok, S::Error> {
    match val {
        Some(inner) => ser.serialize_f64(round2_f64(*inner)),
        None => ser.serialize_none(),
    }
}

// A missing reading is absent on the wire, never a JSON null. Keep
// field order explicit for both hello and subsequent telemetry frames.
macro_rules! payloads {
    ($($name:ident $(+ $trait:ident)* {
        $($key:ident => $ty:ty $(as $ser:literal)?,)*
        $(@optional { $($opt:ident => $inner:ty $(as $format:literal)?,)+ } $($tail:ident => $last:ty,)*)?
    })+) => {
        $(
            #[derive(Debug, Clone, PartialEq, Serialize $(, $trait)*)]
            pub struct $name {
                $(
                    $(#[serde(serialize_with = $ser)])?
                    pub $key: $ty,
                )*
                $($(
                    #[serde(skip_serializing_if = "Option::is_none" $(, serialize_with = $format)?)]
                    pub $opt: Option<$inner>,
                )+
                $(pub $tail: $last,)*
                )?
            }
        )+
    };
}

// Keep constructor order and both wire shapes in one declaration. The
// first hello includes the three flat capacity counters; later
// identity refreshes omit capacities rather than zeroing them.
macro_rules! inventory {
    (system { $($os:ident),+ } hardware { $($hw:ident => $ty:ty,)+ } totals { $($size:ident),+ }) => {
        payloads! {
            Facts + Default + Eq {
                hostname => String,
                $($os => String,)*
                arch => &'static str,
                $($hw => $ty,)*
                agent_version => &'static str,
                ipv4 => String,
                ipv6 => String,
            }
            Capacities + Eq {
                $($size => u64,)*
            }
        }

        impl Facts {
            pub(super) fn host($($os: String,)* $($hw: $ty),*) -> Self {
                Facts {
                    $($os,)*
                    $($hw,)*
                    arch: std::env::consts::ARCH,
                    agent_version: env!("CARGO_PKG_VERSION"),
                    ..Facts::default()
                }
            }

            pub(crate) fn hello(&self, totals: Capacities) -> impl Serialize + '_ {
                #[derive(Debug, Serialize)]
                struct HelloSnapshot<'a> {
                    #[serde(flatten)]
                    identity: &'a Facts,
                    $($size: u64,)*
                }
                HelloSnapshot { identity: self, $($size: totals.$size,)* }
            }
        }
    };
}

inventory! {
    system { os, kernel }
    hardware {
        virt => String,
        cpu_name => String,
        cpu_cores => u32,
    }
    totals { mem_total, swap_total, disk_total }
}

payloads! {
    DiskMount + Eq {
        mount => String,
        fs => String,
        total => u64,
        used => u64,
    }
    ContainerInfo {
        name => String,
        image => String,
        state => String,
        status => String,
        cpu => f64 as "ser_f64_2dp",
        mem => u64,
    }
    GpuInfo {
        name => String,
        util => f64 as "ser_f64_2dp",
        mem_used => u64,
        mem_total => u64,
        @optional {
            temp => f64 as "ser_opt_f64_2dp",
            power_w => f64 as "ser_opt_f64_2dp",
        }
    }
    SmartInfo {
        device => String,
        model => String,
        health => String,
        @optional {
            temp => f64 as "ser_opt_f64_2dp",
            wear_pct => u8,
            power_hours => u64,
        }
    }
    PveInfo + Eq {
        lxc_running => u32,
        lxc_total => u32,
        qemu_running => u32,
        qemu_total => u32,
    }
    UpsInfo + Eq {
        @optional {
            charge_pct => u8,
            load_pct => u8,
            power_w => u32,
            runtime_secs => u64,
        }
        status => String,
    }
    ZfsPool + Eq {
        alloc => u64,
        health => String,
        name => String,
        size => u64,
    }
    PingResult + Default + Eq {
        task_id => i64,
        latency_ms => i32,
        @optional {
            jitter_ms => i32,
            status_code => u16,
            cert_days => i64,
            chain_ok => bool,
        }
    }
}
