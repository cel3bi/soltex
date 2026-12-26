//! Reading JSON that an older or newer Soltex, or a person, may have written.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use crate::curve::CurvePoint;

/// A whole number however it was written, held inside `i32`.
pub(crate) fn whole(value: &Value) -> Option<i32> {
    let number = value.as_f64()?;
    number.is_finite().then(|| number.round() as i32)
}

/// A list where `null` means empty.
pub(crate) fn list<'de, D: Deserializer<'de>, T: DeserializeOwned>(from: D) -> Result<Vec<T>, D::Error> {
    Ok(Option::<Vec<T>>::deserialize(from)?.unwrap_or_default())
}

/// Curve points; entries that aren't points are left out, so one bad entry doesn't lose the curve.
pub(crate) fn points<'de, D: Deserializer<'de>>(from: D) -> Result<Vec<CurvePoint>, D::Error> {
    let Value::Array(entries) = Value::deserialize(from)? else { return Ok(Vec::new()) };
    Ok(entries
        .iter()
        .filter_map(|entry| Some(CurvePoint { temperature: whole(entry.get("Temperature")?)?, duty: whole(entry.get("Duty")?)? }))
        .collect())
}
