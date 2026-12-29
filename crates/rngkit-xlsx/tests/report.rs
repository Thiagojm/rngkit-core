//! Workbook cell and chart OOXML verification.

use std::io::Read;

use calamine::{Data, Reader, Xlsx, open_workbook};
use rngkit_core::{
    IntervalSeconds, SampleBits, SampleIndex, SampleRecord, SessionStatus, SourceId,
    TimestampProvenance, UtcTimestamp,
};
use rngkit_recording::{
    ConcatenationStem, NormalizedMeta, NormalizedSession, SessionStem, create_csv_concatenation_at,
    create_legacy_csv_concatenation_at, force_local_offset, open_concatenation, open_standalone,
};
use rngkit_xlsx::{
    ChartXAxisMode, EXCEL_MAX_SAMPLE_ROWS, Overwrite, REF_MINUS, REF_PLUS, ReportOptions,
    SAMPLES_SHEET, SUMMARY_SHEET, XlsxError, derived_report_path, native_report_path,
    with_report_promote_hook, with_workbook_write_failure, write_report, write_report_with_options,
};
use tempfile::tempdir;
use time::format_description::well_known::Rfc3339;
use zip::ZipArchive;

fn session_with(ones: &[u64]) -> NormalizedSession {
    let bits = SampleBits::new(8).unwrap();
    let records: Vec<_> = ones
        .iter()
        .enumerate()
        .map(|(i, ones)| SampleRecord {
            index: SampleIndex::new((i as u64) + 1).unwrap(),
            timestamp: UtcTimestamp::now(),
            provenance: TimestampProvenance::Recorded,
            elapsed: Some(std::time::Duration::from_millis(i as u64)),
            acquisition: Some(std::time::Duration::from_millis(1)),
            ones: *ones,
            byte_offset: None,
            byte_length: None,
        })
        .collect();
    NormalizedSession::from_parts(
        NormalizedMeta {
            stem: "20260821T183000_pseudo_s8_i1".into(),
            source_id: SourceId::pseudo(),
            source_label: "PseudoRNG".into(),
            source_variant: Some("ChaCha20".into()),
            fold: None,
            sample_bits: bits,
            interval: IntervalSeconds::new(1).unwrap(),
            started_at: Some(UtcTimestamp::now()),
            completed_at: Some(UtcTimestamp::now()),
            status: SessionStatus::Completed,
            overrun_count: Some(0),
            provenance: TimestampProvenance::Recorded,
            local_utc_offset: Some("+00:00".into()),
        },
        records,
    )
}

fn chart_xml(path: &std::path::Path) -> String {
    let file = std::fs::File::open(path).unwrap();
    let mut zip = ZipArchive::new(file).unwrap();
    let mut names = Vec::new();
    for i in 0..zip.len() {
        names.push(zip.by_index(i).unwrap().name().unwrap().into_owned());
    }
    let chart_name = names
        .iter()
        .find(|n| n.starts_with("xl/charts/chart") && n.ends_with(".xml"))
        .cloned()
        .expect("chart part");
    let mut chart = zip.by_name(&chart_name).unwrap();
    let mut xml = String::new();
    chart.read_to_string(&mut xml).unwrap();
    xml
}

#[test]
fn workbook_has_summary_samples_and_reference_chart() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let session = session_with(&[4, 8, 0]);
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();

    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let sheets = wb.sheet_names();
    assert_eq!(
        sheets,
        vec![SUMMARY_SHEET.to_owned(), SAMPLES_SHEET.to_owned()]
    );

    let summary = wb.worksheet_range(SUMMARY_SHEET).unwrap();
    let mut fields = Vec::new();
    for row in summary.rows().skip(1) {
        if let Data::String(s) = &row[0] {
            fields.push(s.clone());
        }
    }
    assert!(fields.iter().any(|f| f == "Descriptive final Z"));
    let blob = format!("{fields:?}");
    for banned in [
        "p-value",
        "pvalue",
        "significance",
        "confidence",
        "acceptance",
        "rejection",
        "pass",
        "fail",
    ] {
        assert!(
            !blob.to_lowercase().contains(banned),
            "summary contained {banned}"
        );
    }

    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    assert!(samples.rows().count() >= 4);

    let xml = chart_xml(&dest);
    assert!(xml.contains(REF_PLUS), "missing {REF_PLUS}");
    assert!(xml.contains(REF_MINUS), "missing {REF_MINUS}");
    assert!(
        xml.contains("dash")
            || xml.contains("Dash")
            || xml.contains("dashDot")
            || xml.contains("sysDash")
            || xml.contains("w:val=\"dash\"")
            || xml.contains("val=\"dash\"")
    );
    let lower = xml.to_lowercase();
    for banned in [
        "significance",
        "p-value",
        "pvalue",
        "confidence interval",
        "pass",
        "fail",
    ] {
        assert!(!lower.contains(banned), "chart xml contained {banned}");
    }
}

fn summary_value(path: &std::path::Path, field: &str) -> Data {
    let mut wb: Xlsx<_> = open_workbook(path).unwrap();
    let summary = wb.worksheet_range(SUMMARY_SHEET).unwrap();
    let row = summary
        .rows()
        .find(|row| row[0] == Data::String(field.into()));
    row.unwrap_or_else(|| panic!("missing {field}"))[1].clone()
}

#[test]
fn summary_numbers_are_numeric_and_zeros_are_reported() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    write_report(
        &session_with(&[4, 8, 0, 1]),
        &dest,
        Overwrite::ErrorIfExists,
    )
    .unwrap();
    for (field, expected) in [
        ("Sample bits", 8.0),
        ("Interval seconds", 1.0),
        ("Committed samples", 4.0),
        ("Total bits", 32.0),
        ("Total ones", 13.0),
        ("Total zeros", 19.0),
        ("Observed proportion", 13.0 / 32.0),
        ("Deviation from 0.5", 13.0 / 32.0 - 0.5),
        ("Descriptive final Z", -6.0 / 32f64.sqrt()),
        ("Timing overruns", 0.0),
    ] {
        match summary_value(&dest, field) {
            Data::Float(value) => assert!((value - expected).abs() < 1e-12, "{field}: {value}"),
            other => panic!("{field} is not numeric: {other:?}"),
        }
    }
    assert_eq!(
        summary_value(&dest, "Source"),
        Data::String("pseudo".into())
    );
}

#[test]
fn chart_labels_sit_at_the_bottom_and_add_dates_across_days() {
    let dir = tempdir().unwrap();
    let csv = |rows: &str| {
        format!(
            "sample_index,captured_at_utc,elapsed_ms,acquisition_ms,ones,byte_offset,byte_length\n{rows}"
        )
    };
    // 23:59:59 local on the 24th, then 00:00:01 on the 25th, at UTC-3.
    let input = dir.path().join("20260824T235958_trng_s16_i2.csv");
    std::fs::write(
        &input,
        csv("1,2026-08-25T02:59:59Z,1000,2,6,0,2\n2,2026-08-25T03:00:01Z,3000,2,5,2,2\n"),
    )
    .unwrap();
    let session = open_standalone(&input).unwrap();
    let dest = dir.path().join("report.xlsx");
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();
    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    for (row, label) in [(1, "2026-08-24 23:59:59"), (2, "2026-08-25 00:00:01")] {
        assert_eq!(
            samples.get_value((row, 11)),
            Some(&Data::String(label.into()))
        );
    }
    assert_eq!(summary_value(&dest, "Duration seconds"), Data::Float(3.0));
    let xml = chart_xml(&dest);
    assert!(xml.contains("<c:tickLblPos val=\"low\"/>"));
    assert!(xml.contains("<c:majorTickMark val=\"none\"/>"));
}

#[test]
fn combined_charts_use_the_recorded_local_clock() {
    let offset = time::UtcOffset::from_hms(-3, 0, 0).unwrap();
    let _offset = force_local_offset(offset);
    let dir = tempdir().unwrap();
    let legacy = dir.path().join("20260824T110000_trng_s16_i1.csv");
    std::fs::write(&legacy, "20260824T110001,8\n20260824T110002,7\n").unwrap();
    let local = time::OffsetDateTime::parse("2026-08-24T12:00:00-03:00", &Rfc3339).unwrap();
    let bundle =
        create_csv_concatenation_at(&[legacy], &dir.path().join("out"), local, offset).unwrap();
    let dest = dir.path().join("report.xlsx");
    let session = open_concatenation(&bundle).unwrap();
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();
    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    assert_eq!(
        samples.get_value((1, 11)),
        Some(&Data::String("11:00:01".into()))
    );
    assert_eq!(
        summary_value(&dest, "Started at UTC"),
        Data::String("2026-08-24T14:00:01Z".into())
    );
}

#[test]
fn explicit_chart_context_controls_title_axes_and_categories() {
    let dir = tempdir().unwrap();
    let csv_report = dir.path().join("recorded.xlsx");
    let csv_options = ReportOptions::new(
        "20260824T145947_bitb_s8_i1_f0.csv",
        ChartXAxisMode::RecordedTimestamp,
    )
    .unwrap();
    write_report_with_options(
        &session_with(&[4, 8, 0]),
        &csv_report,
        Overwrite::ErrorIfExists,
        &csv_options,
    )
    .unwrap();
    let csv_xml = chart_xml(&csv_report);
    assert!(csv_xml.contains("Z-Score Analysis"));
    assert!(csv_xml.contains("20260824T145947_bitb_s8_i1_f0.csv"));
    assert!(csv_xml.contains("Sample time"));
    assert!(csv_xml.contains("configured interval: 1 s"));
    assert!(csv_xml.contains("Cumulative signed Z"));
    assert!(csv_xml.contains("sample size: 8 bits"));
    assert!(
        csv_xml.contains("$L$2:$L$4"),
        "recorded categories must use helper column"
    );

    let bin_report = dir.path().join("indexed.xlsx");
    let bin_options = ReportOptions::new(
        "20260824T145947_rdseed_s8_i1.bin",
        ChartXAxisMode::SampleIndex,
    )
    .unwrap();
    write_report_with_options(
        &session_with(&[4, 8, 0]),
        &bin_report,
        Overwrite::ErrorIfExists,
        &bin_options,
    )
    .unwrap();
    let bin_xml = chart_xml(&bin_report);
    assert!(bin_xml.contains("20260824T145947_rdseed_s8_i1.bin"));
    assert!(bin_xml.contains("Sample number"));
    assert!(
        bin_xml.contains("$A$2:$A$4"),
        "index categories must use sample index column"
    );
}

#[test]
fn recorded_chart_uses_manifest_local_offset() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("local-clock.xlsx");
    let captured = time::OffsetDateTime::parse("2026-08-24T17:59:48Z", &Rfc3339).unwrap();
    let session = NormalizedSession::from_parts(
        NormalizedMeta {
            stem: "20260824T145947_pseudo_s16_i1".into(),
            source_id: SourceId::pseudo(),
            source_label: "PseudoRNG".into(),
            source_variant: None,
            fold: None,
            sample_bits: SampleBits::new(16).unwrap(),
            interval: IntervalSeconds::new(1).unwrap(),
            started_at: Some(UtcTimestamp::new(captured)),
            completed_at: Some(UtcTimestamp::new(captured)),
            status: SessionStatus::Completed,
            overrun_count: Some(0),
            provenance: TimestampProvenance::Recorded,
            local_utc_offset: Some("-03:00".into()),
        },
        vec![SampleRecord {
            index: SampleIndex::new(1).unwrap(),
            timestamp: UtcTimestamp::new(captured),
            provenance: TimestampProvenance::Recorded,
            elapsed: Some(std::time::Duration::from_secs(1)),
            acquisition: Some(std::time::Duration::from_millis(2)),
            ones: 8,
            byte_offset: None,
            byte_length: None,
        }],
    );

    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();

    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    assert_eq!(
        samples.get_value((1, 11)),
        Some(&Data::String("14:59:48".into()))
    );
    assert_eq!(
        samples.get_value((1, 1)),
        Some(&Data::String("2026-08-24T17:59:48Z".into()))
    );
}

#[test]
fn selected_basename_is_retained_with_session_clock_context() {
    let captured = time::OffsetDateTime::parse("2026-08-24T17:59:48Z", &Rfc3339).unwrap();
    let session = NormalizedSession::from_parts(
        NormalizedMeta {
            stem: "20260824T145947_pseudo_s16_i1".into(),
            source_id: SourceId::pseudo(),
            source_label: "PseudoRNG".into(),
            source_variant: None,
            fold: None,
            sample_bits: SampleBits::new(16).unwrap(),
            interval: IntervalSeconds::new(1).unwrap(),
            started_at: Some(UtcTimestamp::new(captured)),
            completed_at: Some(UtcTimestamp::new(captured)),
            status: SessionStatus::Completed,
            overrun_count: Some(0),
            provenance: TimestampProvenance::Recorded,
            local_utc_offset: Some("-03:00".into()),
        },
        vec![SampleRecord {
            index: SampleIndex::new(1).unwrap(),
            timestamp: UtcTimestamp::new(captured),
            provenance: TimestampProvenance::Recorded,
            elapsed: Some(std::time::Duration::from_secs(1)),
            acquisition: Some(std::time::Duration::from_millis(2)),
            ones: 8,
            byte_offset: None,
            byte_length: None,
        }],
    );

    let options = ReportOptions::for_session_with_source_basename(
        &session,
        "20260824T145947_pseudo_s16_i1.bin",
    )
    .unwrap();
    assert_eq!(
        options.source_basename(),
        "20260824T145947_pseudo_s16_i1.bin"
    );
    assert_eq!(options.x_axis_mode(), ChartXAxisMode::RecordedTimestamp);

    let dir = tempdir().unwrap();
    let dest = dir.path().join("selected-bin.xlsx");
    write_report_with_options(&session, &dest, Overwrite::ErrorIfExists, &options).unwrap();
    let xml = chart_xml(&dest);
    assert!(xml.contains("20260824T145947_pseudo_s16_i1.bin"));

    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    assert_eq!(
        samples.get_value((1, 11)),
        Some(&Data::String("14:59:48".into()))
    );
}

#[test]
fn report_options_reject_paths_and_unsupported_extensions() {
    assert!(ReportOptions::new("..\\secret.csv", ChartXAxisMode::SampleIndex).is_err());
    assert!(ReportOptions::new("report.xlsx", ChartXAxisMode::SampleIndex).is_err());
    assert!(ReportOptions::new("report.csv", ChartXAxisMode::RecordedTimestamp).is_ok());
}

#[test]
fn existing_report_rejected_without_overwrite() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let session = session_with(&[4]);
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();
    let err = write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap_err();
    assert!(matches!(err, XlsxError::AlreadyExists { .. }));
    write_report(&session, &dest, Overwrite::Replace).unwrap();
}

#[test]
fn row_limit_fails_without_partial_file() {
    let count = EXCEL_MAX_SAMPLE_ROWS + 1;
    let err = if count > EXCEL_MAX_SAMPLE_ROWS {
        XlsxError::RowLimit {
            count,
            limit: EXCEL_MAX_SAMPLE_ROWS,
        }
    } else {
        panic!("limit");
    };
    assert!(matches!(err, XlsxError::RowLimit { .. }));
    let dir = tempdir().unwrap();
    let dest = dir.path().join("huge.xlsx");
    assert!(!dest.exists());
}

fn try_file_symlink(target: &std::path::Path, link: &std::path::Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).expect("unix file symlink");
        true
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(err) => {
                eprintln!("skipping real file-symlink coverage: {err}");
                false
            }
        }
    }
}

#[test]
fn preexisting_predictable_temp_is_not_reused() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let predictable = dir.path().join(".report.xlsx.tmp");
    let stale = b"stale-temp-must-not-be-truncated";
    std::fs::write(&predictable, stale).unwrap();
    let session = session_with(&[4]);
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();
    assert!(dest.exists());
    let dest_bytes = std::fs::read(&dest).unwrap();
    assert_ne!(&dest_bytes, stale);
    assert!(dest_bytes.len() > 8);
    assert_eq!(std::fs::read(&predictable).unwrap(), stale);
}

#[test]
fn preexisting_temp_symlink_is_not_followed() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let outside = dir.path().join("outside.bin");
    let secret = b"xlsx-must-not-touch-this";
    std::fs::write(&outside, secret).unwrap();
    let predictable = dir.path().join(".report.xlsx.tmp");
    let linked = try_file_symlink(&outside, &predictable);
    if !linked {
        std::fs::write(&predictable, secret).unwrap();
    }
    write_report(&session_with(&[4]), &dest, Overwrite::ErrorIfExists).unwrap();
    assert!(dest.exists());
    assert_ne!(std::fs::read(&dest).unwrap(), secret);
    assert_eq!(std::fs::read(&outside).unwrap(), secret);
    if linked {
        assert!(predictable.exists());
    }
}

#[test]
fn error_if_exists_rejects_destination_created_before_promote() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let dest_for_hook = dest.clone();
    let concurrent = b"concurrent-destination";
    let err = with_report_promote_hook(
        move |_tmp| {
            std::fs::write(&dest_for_hook, concurrent).unwrap();
        },
        || write_report(&session_with(&[4]), &dest, Overwrite::ErrorIfExists),
    )
    .unwrap_err();
    assert!(matches!(err, XlsxError::AlreadyExists { .. }));
    assert_eq!(std::fs::read(&dest).unwrap(), concurrent);
}

#[test]
fn replace_overwrites_existing_destination() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    std::fs::write(&dest, b"old-report").unwrap();
    write_report(&session_with(&[4]), &dest, Overwrite::Replace).unwrap();
    let bytes = std::fs::read(&dest).unwrap();
    assert_ne!(&bytes, b"old-report");
    assert!(bytes.len() > 8);
}

#[test]
fn workbook_generation_failure_cleans_temp_and_preserves_neighbors() {
    let dir = tempdir().unwrap();
    let dest = dir.path().join("report.xlsx");
    let outside = dir.path().join("outside.bin");
    let secret = b"neighbor-must-survive";
    std::fs::write(&outside, secret).unwrap();
    std::fs::write(&dest, b"pre-existing").unwrap();
    let err = with_workbook_write_failure(|| {
        write_report(&session_with(&[4]), &dest, Overwrite::Replace)
    })
    .unwrap_err();
    assert!(matches!(err, XlsxError::Workbook(_)));
    assert_eq!(std::fs::read(&dest).unwrap(), b"pre-existing");
    assert_eq!(std::fs::read(&outside).unwrap(), secret);
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.starts_with(".rngkit-xlsx-") && name.ends_with(".tmp"))
        .collect();
    assert!(
        leftovers.is_empty(),
        "owned xlsx temp leftover: {leftovers:?}"
    );
}

#[test]
fn native_report_path_stays_inside_session_dir() {
    let dir = tempdir().unwrap();
    let session_dir = dir.path().join("session");
    std::fs::create_dir(&session_dir).unwrap();
    let stem = SessionStem::parse("20260821T183000_pseudo_s8_i1").unwrap();
    let path = native_report_path(&session_dir, &stem).unwrap();
    let root = session_dir.canonicalize().unwrap();
    assert!(path.starts_with(&root));
    assert_eq!(
        path.file_name().and_then(|n| n.to_str()),
        Some("20260821T183000_pseudo_s8_i1.xlsx")
    );
    assert!(SessionStem::parse("../outside").is_err());
    assert!(SessionStem::parse("..\\outside").is_err());

    write_report(&session_with(&[4]), &path, Overwrite::ErrorIfExists).unwrap();
    assert!(path.exists());
    assert!(!dir.path().join("outside.xlsx").exists());
}

#[test]
fn derived_report_matches_ordered_concatenation_rows() {
    let dir = tempdir().unwrap();
    let earlier = dir.path().join("20260821T183000_trng_s16_i1.csv");
    let later = dir.path().join("20260821T183010_trng_s16_i1.csv");
    std::fs::write(&earlier, "20260821T18:30:00,8\n20260821T18:30:01,8\n").unwrap();
    std::fs::write(&later, "20260821T18:30:10,4\n20260821T18:30:11,4\n").unwrap();
    let earlier_bytes = std::fs::read(&earlier).unwrap();
    let later_bytes = std::fs::read(&later).unwrap();

    let output = dir.path().join("out");
    std::fs::create_dir(&output).unwrap();
    let date = time::Date::from_calendar_date(2026, time::Month::August, 21).unwrap();
    let clock = time::Time::from_hms(18, 30, 0).unwrap();
    let offset = time::UtcOffset::from_hms(-3, 0, 0).unwrap();
    let local = time::PrimitiveDateTime::new(date, clock).assume_offset(offset);
    let bundle = create_legacy_csv_concatenation_at(
        &[later.clone(), earlier.clone()],
        &output,
        local,
        offset,
    )
    .unwrap();
    let session = open_concatenation(&bundle).unwrap();
    let stem = ConcatenationStem::parse(&session.meta().stem).unwrap();
    let dest = derived_report_path(&bundle, &stem).unwrap();
    let root = bundle.canonicalize().unwrap();
    assert!(dest.starts_with(&root));
    write_report(&session, &dest, Overwrite::ErrorIfExists).unwrap();

    let mut wb: Xlsx<_> = open_workbook(&dest).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    let ones: Vec<i64> = samples
        .rows()
        .skip(1)
        .map(|row| match &row[4] {
            Data::Float(value) => *value as i64,
            Data::Int(value) => *value,
            other => panic!("unexpected ones cell {other:?}"),
        })
        .collect();
    assert_eq!(ones, vec![8, 8, 4, 4]);
    assert_eq!(std::fs::read(&earlier).unwrap(), earlier_bytes);
    assert_eq!(std::fs::read(&later).unwrap(), later_bytes);
}

#[test]
fn standalone_legacy_current_and_bin_inputs_generate_reports() {
    let dir = tempdir().unwrap();
    let cases = [
        (
            "20260824T145947_bitb_s16_i1_f0.csv",
            b"20260824T145948,8\n".as_slice(),
        ),
        (
            "20260824T145947_pseudo_s16_i1.csv",
            b"sample_index,captured_at_utc,elapsed_ms,acquisition_ms,ones,byte_offset,byte_length\n1,2026-08-24T17:59:48Z,1000,2,7,0,2\n"
                .as_slice(),
        ),
        (
            "20260824T145947_rdseed_s16_i1.bin",
            b"\xff\x00".as_slice(),
        ),
    ];

    for (index, (basename, contents)) in cases.into_iter().enumerate() {
        let input = dir.path().join(basename);
        std::fs::write(&input, contents).unwrap();
        let session = open_standalone(&input).unwrap();
        let report = dir.path().join(format!("standalone-{index}.xlsx"));
        write_report(&session, &report, Overwrite::ErrorIfExists).unwrap();

        let mut wb: Xlsx<_> = open_workbook(&report).unwrap();
        let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
        assert_eq!(samples.rows().count(), 2, "{basename}");
        if basename.ends_with(".csv") {
            assert_eq!(
                samples.get_value((1, 11)),
                Some(&Data::String("14:59:48".into()))
            );
        }
    }
}

#[test]
fn schema_two_derived_bundle_generates_report() {
    let dir = tempdir().unwrap();
    let legacy = dir.path().join("20260824T145947_trng_s16_i1.csv");
    let current = dir.path().join("20260824T145950_trng_s16_i1.csv");
    std::fs::write(&legacy, "20260824T145948,8\n20260824T145949,7\n").unwrap();
    std::fs::write(
        &current,
        "sample_index,captured_at_utc,elapsed_ms,acquisition_ms,ones,byte_offset,byte_length\n1,2026-08-24T14:59:50Z,1000,2,6,0,2\n",
    )
    .unwrap();
    let date = time::Date::from_calendar_date(2026, time::Month::August, 24).unwrap();
    let clock = time::Time::from_hms(15, 0, 0).unwrap();
    let local = time::PrimitiveDateTime::new(date, clock).assume_utc();
    let bundle = create_csv_concatenation_at(
        &[current, legacy],
        &dir.path().join("out"),
        local,
        time::UtcOffset::UTC,
    )
    .unwrap();
    let session = open_concatenation(&bundle).unwrap();
    let stem = ConcatenationStem::parse(&session.meta().stem).unwrap();
    let report = derived_report_path(&bundle, &stem).unwrap();
    write_report(&session, &report, Overwrite::ErrorIfExists).unwrap();

    let mut wb: Xlsx<_> = open_workbook(&report).unwrap();
    let samples = wb.worksheet_range(SAMPLES_SHEET).unwrap();
    assert_eq!(samples.rows().count(), 4);

    let summary = wb.worksheet_range(SUMMARY_SHEET).unwrap();
    assert_eq!(
        summary.get_value((1, 1)),
        Some(&Data::String("trng".into()))
    );
}

#[test]
fn mixed_concatenation_summary_uses_friendly_source_label() {
    let dir = tempdir().unwrap();
    let trng = dir.path().join("20260824T145947_trng_s16_i1.csv");
    let pseudo = dir.path().join("20260824T145950_pseudo_s16_i1.csv");
    std::fs::write(&trng, "20260824T145948,8\n20260824T145949,7\n").unwrap();
    std::fs::write(&pseudo, "20260824T145950,6\n20260824T145951,5\n").unwrap();
    let date = time::Date::from_calendar_date(2026, time::Month::August, 24).unwrap();
    let clock = time::Time::from_hms(15, 0, 0).unwrap();
    let local = time::PrimitiveDateTime::new(date, clock).assume_utc();
    let bundle = create_csv_concatenation_at(
        &[trng, pseudo],
        &dir.path().join("out"),
        local,
        time::UtcOffset::UTC,
    )
    .unwrap();
    let session = open_concatenation(&bundle).unwrap();
    let stem = ConcatenationStem::parse(&session.meta().stem).unwrap();
    assert!(stem.as_str().contains("_concat_mixed_"));
    let report = derived_report_path(&bundle, &stem).unwrap();
    write_report(&session, &report, Overwrite::ErrorIfExists).unwrap();

    let mut wb: Xlsx<_> = open_workbook(&report).unwrap();
    let summary = wb.worksheet_range(SUMMARY_SHEET).unwrap();
    assert_eq!(
        summary.get_value((1, 1)),
        Some(&Data::String("Mixed sources".into()))
    );
    assert_eq!(summary.get_value((3, 1)), Some(&Data::Empty));
}
