//! CUE `"time"` standard library package.

use std::sync::Arc;

use chrono::{DateTime, Datelike, Timelike, Utc};
use num_bigint::BigInt;
use rscue_core::num::CueInt;
use rscue_core::value::{
    BottomKind, MaterializedStruct, MaterializedValue, ValidatorConstraint, ValidatorError,
    ValueKind, ValueView,
};

use crate::go_time::{
    format_go_duration, format_go_time, format_rfc3339_nano, parse_go_duration, parse_go_time,
};
use crate::helpers::{require_i64, require_str};
use crate::traits::{
    DefaultStdlibPackage, ParameterizedValidatorBuiltin, ParameterizedValidatorBuiltinNewArgs,
    StdlibPackage, ZeroArgValidatorBuiltin, ZeroArgValidatorBuiltinNewArgs,
};

const RFC3339_NANO_LAYOUT: &str = "2006-01-02T15:04:05.999999999Z07:00";

/// Builds the `"time"` standard library package.
pub fn build_package() -> impl StdlibPackage {
    DefaultStdlibPackage::new("time")
        // Duration unit constants
        .with_const("Nanosecond", MaterializedValue::int(1))
        .with_const("Microsecond", MaterializedValue::int(1_000))
        .with_const("Millisecond", MaterializedValue::int(1_000_000))
        .with_const("Second", MaterializedValue::int(1_000_000_000))
        .with_const("Minute", MaterializedValue::int(60_000_000_000))
        .with_const("Hour", MaterializedValue::int(3_600_000_000_000))
        // Predefined format layout constants
        .with_const(
            "ANSIC",
            MaterializedValue::string("Mon Jan _2 15:04:05 2006"),
        )
        .with_const(
            "UnixDate",
            MaterializedValue::string("Mon Jan _2 15:04:05 MST 2006"),
        )
        .with_const(
            "RubyDate",
            MaterializedValue::string("Mon Jan 02 15:04:05 -0700 2006"),
        )
        .with_const("RFC822", MaterializedValue::string("02 Jan 06 15:04 MST"))
        .with_const(
            "RFC822Z",
            MaterializedValue::string("02 Jan 06 15:04 -0700"),
        )
        .with_const(
            "RFC850",
            MaterializedValue::string("Monday, 02-Jan-06 15:04:05 MST"),
        )
        .with_const(
            "RFC1123",
            MaterializedValue::string("Mon, 02 Jan 2006 15:04:05 MST"),
        )
        .with_const(
            "RFC1123Z",
            MaterializedValue::string("Mon, 02 Jan 2006 15:04:05 -0700"),
        )
        .with_const(
            "RFC3339",
            MaterializedValue::string("2006-01-02T15:04:05Z07:00"),
        )
        .with_const(
            "RFC3339Nano",
            MaterializedValue::string(RFC3339_NANO_LAYOUT),
        )
        .with_const("RFC3339Date", MaterializedValue::string("2006-01-02"))
        .with_const("Kitchen", MaterializedValue::string("3:04PM"))
        .with_const("Kitchen24", MaterializedValue::string("15:04"))
        // Additional Go stdlib layout aliases
        .with_const("DateOnly", MaterializedValue::string("2006-01-02"))
        .with_const("TimeOnly", MaterializedValue::string("15:04:05"))
        .with_const("DateTime", MaterializedValue::string("2006-01-02 15:04:05"))
        // Month constants
        .with_const("January", MaterializedValue::int(1))
        .with_const("February", MaterializedValue::int(2))
        .with_const("March", MaterializedValue::int(3))
        .with_const("April", MaterializedValue::int(4))
        .with_const("May", MaterializedValue::int(5))
        .with_const("June", MaterializedValue::int(6))
        .with_const("July", MaterializedValue::int(7))
        .with_const("August", MaterializedValue::int(8))
        .with_const("September", MaterializedValue::int(9))
        .with_const("October", MaterializedValue::int(10))
        .with_const("November", MaterializedValue::int(11))
        .with_const("December", MaterializedValue::int(12))
        // Weekday constants
        .with_const("Sunday", MaterializedValue::int(0))
        .with_const("Monday", MaterializedValue::int(1))
        .with_const("Tuesday", MaterializedValue::int(2))
        .with_const("Wednesday", MaterializedValue::int(3))
        .with_const("Thursday", MaterializedValue::int(4))
        .with_const("Friday", MaterializedValue::int(5))
        .with_const("Saturday", MaterializedValue::int(6))
        // Validators and functions
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "time",
                symbol: "Time",
                constraint: TimeFormatValidator {
                    fn_name: "time.Time",
                    layout: RFC3339_NANO_LAYOUT.to_string(),
                },
                error_on_direct_false: true,
            },
        ))
        .with_builtin(ParameterizedValidatorBuiltin::new(
            ParameterizedValidatorBuiltinNewArgs {
                package_path: "time",
                symbol: "Format",
                constraint_arity: 1,
                error_on_direct_false: true,
                factory: |args| {
                    let layout = require_str(args[0], "time.Format layout")?.to_string();
                    Ok(Arc::new(TimeFormatValidator {
                        fn_name: "time.Format",
                        layout,
                    }))
                },
            },
        ))
        .with_fn("FormatString", 2..=2, format_string)
        .with_fn("Parse", 2..=2, parse_fn)
        .with_fn("Unix", 2..=2, unix_fn)
        .with_fn("ToUnix", 1..=1, to_unix)
        .with_fn("ToUnixNano", 1..=1, to_unix_nano)
        .with_fn("Split", 1..=1, split)
        .with_builtin(ZeroArgValidatorBuiltin::new(
            ZeroArgValidatorBuiltinNewArgs {
                package_path: "time",
                symbol: "Duration",
                constraint: DurationValidator,
                error_on_direct_false: true,
            },
        ))
        .with_fn("ParseDuration", 1..=1, parse_duration_fn)
        .with_fn("FormatDuration", 1..=1, format_duration_fn)
}

#[derive(Debug)]
struct TimeFormatValidator {
    fn_name: &'static str,
    layout: String,
}

impl ValidatorConstraint for TimeFormatValidator {
    fn name(&self) -> &str {
        self.fn_name
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, self.fn_name)?;
        parse_go_time(&self.layout, s).map(|_| ())
    }

    fn describe(&self) -> String {
        if self.fn_name == "time.Time" {
            "time.Time()".to_string()
        } else {
            format!("time.Format({:?})", self.layout)
        }
    }
}

#[derive(Debug)]
struct DurationValidator;

impl ValidatorConstraint for DurationValidator {
    fn name(&self) -> &str {
        "time.Duration"
    }

    fn expected_kind(&self) -> ValueKind {
        ValueKind::String
    }

    fn validate(&self, value: &dyn ValueView) -> Result<(), ValidatorError> {
        let s = require_str(value, "time.Duration")?;
        parse_go_duration(s).map(|_| ())
    }

    fn describe(&self) -> String {
        "time.Duration()".to_string()
    }
}

fn parse_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let layout = require_str(args[0], "time.Parse layout")?;
    let value = require_str(args[1], "time.Parse value")?;
    let dt = parse_go_time(layout, value)?;
    Ok(MaterializedValue::string(format_rfc3339_nano(&dt)))
}

fn format_string(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let layout = require_str(args[0], "time.FormatString layout")?;
    let value = require_str(args[1], "time.FormatString value")?;
    let dt = parse_go_time(RFC3339_NANO_LAYOUT, value)?;
    Ok(MaterializedValue::string(format_go_time(layout, &dt)))
}

fn unix_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let mut sec = require_i64(args[0], "time.Unix sec")?;
    let mut nsec = require_i64(args[1], "time.Unix nsec")?;
    if !(0..1_000_000_000).contains(&nsec) {
        let carry = nsec.div_euclid(1_000_000_000);
        nsec = nsec.rem_euclid(1_000_000_000);
        sec = sec.checked_add(carry).ok_or_else(|| {
            ValidatorError::new(BottomKind::EvalError, "time.Unix timestamp overflow")
        })?;
    }
    let dt: DateTime<Utc> = DateTime::from_timestamp(sec, u32::try_from(nsec).unwrap_or(0))
        .ok_or_else(|| {
            ValidatorError::new(BottomKind::EvalError, "time.Unix timestamp out of range")
        })?;
    Ok(MaterializedValue::string(format_rfc3339_nano(&dt)))
}

fn to_unix(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let value = require_str(args[0], "time.ToUnix")?;
    let dt = parse_go_time(RFC3339_NANO_LAYOUT, value)?;
    Ok(MaterializedValue::int(dt.timestamp()))
}

fn to_unix_nano(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let value = require_str(args[0], "time.ToUnixNano")?;
    let dt = parse_go_time(RFC3339_NANO_LAYOUT, value)?;
    let nanos = BigInt::from(dt.timestamp()) * 1_000_000_000i64 + dt.timestamp_subsec_nanos();
    Ok(MaterializedValue::Int(Some(CueInt::from_bigint(nanos))))
}

fn split(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let value = require_str(args[0], "time.Split")?;
    let dt = parse_go_time(RFC3339_NANO_LAYOUT, value)?;
    let st = MaterializedStruct::new()
        .with_field("year", MaterializedValue::int(i64::from(dt.year())))
        .with_field("month", MaterializedValue::int(i64::from(dt.month())))
        .with_field("day", MaterializedValue::int(i64::from(dt.day())))
        .with_field("hour", MaterializedValue::int(i64::from(dt.hour())))
        .with_field("minute", MaterializedValue::int(i64::from(dt.minute())))
        .with_field("second", MaterializedValue::int(i64::from(dt.second())))
        .with_field(
            "nanosecond",
            MaterializedValue::int(i64::from(dt.nanosecond())),
        );
    Ok(MaterializedValue::Struct(st))
}

fn parse_duration_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let s = require_str(args[0], "time.ParseDuration")?;
    let ns = parse_go_duration(s)?;
    Ok(MaterializedValue::int(ns))
}

fn format_duration_fn(args: &[&dyn ValueView]) -> Result<MaterializedValue, ValidatorError> {
    let d = require_i64(args[0], "time.FormatDuration")?;
    Ok(MaterializedValue::string(format_go_duration(d)))
}
