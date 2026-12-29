//! Legacy files store local wall-clock values; everything normalized is UTC.

use std::path::{Path, PathBuf};

use rngkit_recording::{
    RecordingError, create_csv_concatenation_at, force_local_offset, inspect_csv_inputs,
    open_concatenation, open_standalone,
};
use tempfile::tempdir;
use time::format_description::well_known::Rfc3339;
use time::{OffsetDateTime, UtcOffset};

const HEADER: &str =
    "sample_index,captured_at_utc,elapsed_ms,acquisition_ms,ones,byte_offset,byte_length\n";

fn brt() -> UtcOffset {
    UtcOffset::from_hms(-3, 0, 0).unwrap()
}

fn utc(raw: &str) -> OffsetDateTime {
    OffsetDateTime::parse(raw, &Rfc3339).unwrap()
}

fn write(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).unwrap();
    path
}

/// Current session at 10:00 local (13:00Z).
fn current(dir: &Path) -> PathBuf {
    write(
        dir,
        "20260824T100000_trng_s16_i1.csv",
        &format!(
            "{HEADER}1,2026-08-24T13:00:01Z,1000,2,6,0,2\n2,2026-08-24T13:00:02Z,2000,2,5,2,2\n"
        ),
    )
}

#[test]
fn mixed_inputs_are_ordered_by_real_time() {
    let _offset = force_local_offset(brt());
    let dir = tempdir().unwrap();
    let legacy = write(
        dir.path(),
        "20260824T110000_trng_s16_i1.csv",
        "20260824T110001,8\n20260824T110002,7\n",
    );
    let current = current(dir.path());

    let preview = inspect_csv_inputs(&[legacy.clone(), current.clone()]).unwrap();
    assert_eq!(
        preview.inputs()[0].basename(),
        "20260824T100000_trng_s16_i1.csv"
    );
    assert_eq!(
        preview.inputs()[1].first_timestamp().inner(),
        utc("2026-08-24T14:00:01Z")
    );

    let local = utc("2026-08-24T12:00:00-03:00");
    let bundle =
        create_csv_concatenation_at(&[legacy, current], &dir.path().join("out"), local, brt())
            .unwrap();
    let session = open_concatenation(&bundle).unwrap();
    let ones: Vec<u64> = session.records().iter().map(|record| record.ones).collect();
    assert_eq!(ones, [6, 5, 8, 7]);
    assert_eq!(session.meta().local_utc_offset.as_deref(), Some("-03:00"));
}

#[test]
fn mixed_inputs_detect_real_overlap_only() {
    let _offset = force_local_offset(brt());
    let dir = tempdir().unwrap();
    let current = current(dir.path());
    let overlapping = write(
        dir.path(),
        "20260824T095959_trng_s16_i1.csv",
        "20260824T100001,8\n20260824T100003,7\n",
    );
    assert!(matches!(
        inspect_csv_inputs(&[current.clone(), overlapping]),
        Err(RecordingError::OverlappingConcatenationRanges { .. })
    ));
    let unrelated = write(
        dir.path(),
        "20260824T130000_trng_s16_i1.csv",
        "20260824T130001,8\n20260824T130002,7\n",
    );
    assert!(inspect_csv_inputs(&[current, unrelated]).is_ok());
}

/// Bundles written before the conversion hold legacy wall clocks labelled UTC.
#[test]
fn older_derived_bundles_keep_their_displayed_clock() {
    let dir = tempdir().unwrap();
    let legacy = write(
        dir.path(),
        "20260824T110000_trng_s16_i1.csv",
        "20260824T110001,8\n20260824T110002,7\n",
    );
    let _offset = force_local_offset(UtcOffset::UTC);
    let local = utc("2026-08-24T12:00:00-03:00");
    let bundle =
        create_csv_concatenation_at(&[legacy], &dir.path().join("out"), local, brt()).unwrap();
    let session = open_concatenation(&bundle).unwrap();
    assert_eq!(session.meta().local_utc_offset.as_deref(), Some("+00:00"));
}

#[test]
fn standalone_current_csv_uses_real_start() {
    // The offset comes from the file, not from this computer.
    let _offset = force_local_offset(UtcOffset::UTC);
    let dir = tempdir().unwrap();
    let session = open_standalone(current(dir.path())).unwrap();
    let meta = session.meta();
    assert_eq!(
        meta.started_at.unwrap().inner(),
        utc("2026-08-24T13:00:00Z")
    );
    assert_eq!(
        meta.completed_at.unwrap().inner(),
        utc("2026-08-24T13:00:02Z")
    );
    assert_eq!(meta.local_utc_offset.as_deref(), Some("-03:00"));
}

#[test]
fn standalone_legacy_and_bin_report_utc() {
    let _offset = force_local_offset(brt());
    let dir = tempdir().unwrap();
    let csv = write(
        dir.path(),
        "20260824T110000_trng_s16_i1.csv",
        "20260824T110001,8\n20260824T110002,7\n",
    );
    let flat = write(
        dir.path(),
        "20260824T120000_concat_trng_s16_i1.csv",
        "20260824T110001,8\n20260824T110002,7\n",
    );
    let bin = dir.path().join("20260824T110000_rdseed_s16_i1.bin");
    std::fs::write(&bin, [0xff, 0x00, 0xff, 0x00]).unwrap();
    for (path, start, end) in [
        (csv, "2026-08-24T14:00:00Z", "2026-08-24T14:00:02Z"),
        (flat, "2026-08-24T14:00:01Z", "2026-08-24T14:00:02Z"),
        (bin, "2026-08-24T14:00:00Z", "2026-08-24T14:00:01Z"),
    ] {
        let session = open_standalone(&path).unwrap();
        let meta = session.meta();
        assert_eq!(meta.started_at.unwrap().inner(), utc(start), "{path:?}");
        assert_eq!(meta.completed_at.unwrap().inner(), utc(end), "{path:?}");
        assert_eq!(meta.local_utc_offset.as_deref(), Some("-03:00"), "{path:?}");
    }
}
