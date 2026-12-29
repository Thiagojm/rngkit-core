//! Local wall-clock to UTC conversion for inputs that do not record an offset.

use std::cell::Cell;

use rngkit_core::UtcTimestamp;
use time::{OffsetDateTime, UtcOffset};

use crate::error::RecordingError;

thread_local! {
    static FORCED_OFFSET: Cell<Option<UtcOffset>> = const { Cell::new(None) };
}

/// Restores the previous local offset when dropped.
#[doc(hidden)]
#[must_use]
pub struct ForcedLocalOffset(Option<UtcOffset>);

impl Drop for ForcedLocalOffset {
    fn drop(&mut self) {
        FORCED_OFFSET.set(self.0);
    }
}

/// Fixes the local offset on this thread so tests do not depend on the host.
#[doc(hidden)]
pub fn force_local_offset(offset: UtcOffset) -> ForcedLocalOffset {
    ForcedLocalOffset(FORCED_OFFSET.replace(Some(offset)))
}

/// Offset of this computer's time zone at a UTC instant, including past DST.
pub(crate) fn local_offset_at(utc: OffsetDateTime) -> Result<UtcOffset, RecordingError> {
    match FORCED_OFFSET.get() {
        Some(offset) => Ok(offset),
        None => UtcOffset::local_offset_at(utc).map_err(|_| RecordingError::LocalOffsetUnavailable),
    }
}

/// Converts a wall-clock value parsed as if it were UTC into real UTC.
///
/// Legacy files do not record their time zone, so this computer's is assumed.
pub(crate) fn wall_clock_to_utc(wall: OffsetDateTime) -> Result<UtcTimestamp, RecordingError> {
    let guess = local_offset_at(wall)?;
    let offset = local_offset_at(wall - offset_duration(guess))?;
    Ok(UtcTimestamp::new(wall - offset_duration(offset)))
}

/// Infers the recording offset from a filename wall clock and its UTC instant.
///
/// Returns `None` when the difference is not close to a 15-minute offset.
pub(crate) fn infer_offset(
    wall: OffsetDateTime,
    utc: OffsetDateTime,
    tolerance_seconds: i64,
) -> Option<UtcOffset> {
    let difference = (wall - utc).whole_seconds();
    let rounded = (difference + 450 * difference.signum()) / 900 * 900;
    if !(-43_200..=50_400).contains(&rounded) || (difference - rounded).abs() > tolerance_seconds {
        return None;
    }
    UtcOffset::from_whole_seconds(i32::try_from(rounded).ok()?).ok()
}

fn offset_duration(offset: UtcOffset) -> time::Duration {
    time::Duration::seconds(i64::from(offset.whole_seconds()))
}
