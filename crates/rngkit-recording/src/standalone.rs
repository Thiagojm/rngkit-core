//! Format-neutral standalone input detection and normalization.

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use rngkit_core::{SampleBits, SampleRecord, SessionStatus, TimestampProvenance, UtcTimestamp};
use time::UtcOffset;

use crate::NATIVE_CSV_COLUMNS;
use crate::concatenation::ConcatenationStem;
use crate::error::RecordingError;
use crate::legacy_v3::{bin::LegacyBinReader, csv, open_legacy};
use crate::local_time::{infer_offset, local_offset_at, wall_clock_to_utc};
use crate::manifest::format_offset;
use crate::naming::SessionStem;
use crate::native::reader::read_current_csv;
use crate::normalized::{NormalizedMeta, NormalizedSession, StandaloneInputFormat};

/// Opens one current or legacy CSV/BIN without requiring a manifest.
///
/// The filename stem supplies source, sample size, interval, and fold. A
/// same-stem sibling is validated when present; no input is modified.
pub fn open_standalone(path: impl AsRef<Path>) -> Result<NormalizedSession, RecordingError> {
    let path = path.as_ref();
    let stem_string = file_stem(path)?;
    let extension = path.extension().and_then(|value| value.to_str());
    if extension == Some("csv") && ConcatenationStem::parse(&stem_string).is_ok() {
        return open_flat_legacy_concatenation(path);
    }
    let stem = SessionStem::parse(&stem_string)?;
    match extension {
        Some("csv") => match detect_csv_format(path)? {
            StandaloneInputFormat::CurrentCsv => {
                open_current_csv_standalone(path, &stem_string, &stem)
            }
            StandaloneInputFormat::LegacyV3Csv => open_legacy(path),
            StandaloneInputFormat::Bin => unreachable!("BIN cannot be detected from a CSV path"),
            StandaloneInputFormat::FlatLegacyConcatenation => {
                unreachable!("flat concatenation is classified from its canonical stem")
            }
        },
        Some("bin") => open_bin_standalone(path, &stem_string, &stem),
        _ => Err(RecordingError::InvalidName {
            reason: "standalone input must have a .csv or .bin extension".into(),
        }),
    }
}

/// Opens one canonical flat legacy concatenation CSV without a manifest.
///
/// The concatenation stem remains distinct from [`SessionStem`]. The CSV is
/// read-only and must contain headerless legacy timestamp/one-count rows. Its
/// first and last recorded timestamps become the normalized sample range; the
/// creation timestamp in the filename is not substituted for them.
pub fn open_flat_legacy_concatenation(
    path: impl AsRef<Path>,
) -> Result<NormalizedSession, RecordingError> {
    let path = path.as_ref();
    if path.extension().and_then(|value| value.to_str()) != Some("csv") {
        return Err(RecordingError::InvalidName {
            reason: "flat legacy concatenation input must have a .csv extension".into(),
        });
    }
    let stem_string = file_stem(path)?;
    let stem = ConcatenationStem::parse(&stem_string)?;
    validate_legacy_source(stem.source())?;
    if matches!(detect_csv_format(path)?, StandaloneInputFormat::CurrentCsv) {
        return Err(RecordingError::InvalidNativeCsvHeader {
            basename: input_basename(path)?,
        });
    }
    let rows = csv::read_legacy_csv(path, stem.sample_bits())?;
    if rows.is_empty() {
        return Err(RecordingError::EmptyConcatenationInput {
            basename: input_basename(path)?,
        });
    }
    for pair in rows.windows(2) {
        if pair[1].timestamp < pair[0].timestamp {
            return Err(RecordingError::DecreasingConcatenationTimestamp {
                basename: input_basename(path)?,
            });
        }
    }
    let records = csv::records_from_csv(&rows)?;
    let first = records.first().expect("nonempty rows").timestamp;
    let last = records.last().expect("nonempty rows").timestamp;
    let offset = local_offset_at(first.inner())?;
    Ok(NormalizedSession::from_parts(
        NormalizedMeta {
            stem: stem_string,
            source_id: stem.source().clone(),
            source_label: source_label(stem.source().as_str()),
            source_variant: None,
            fold: stem.fold(),
            sample_bits: stem.sample_bits(),
            interval: stem.interval(),
            started_at: Some(first),
            completed_at: Some(last),
            status: SessionStatus::Completed,
            overrun_count: None,
            provenance: TimestampProvenance::Recorded,
            local_utc_offset: Some(format_offset(offset)),
        },
        records,
    ))
}

/// Detects the exact current native header or the headerless legacy format.
pub(crate) fn detect_csv_format(path: &Path) -> Result<StandaloneInputFormat, RecordingError> {
    let file = File::open(path)?;
    let reader = BufReader::new(file);
    let expected = NATIVE_CSV_COLUMNS.join(",");
    for line in reader.lines() {
        let line = line?;
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed == expected {
            return Ok(StandaloneInputFormat::CurrentCsv);
        }
        if trimmed
            .split(',')
            .next()
            .is_some_and(|first| first.trim() == "sample_index")
        {
            return Err(RecordingError::InvalidNativeCsvHeader {
                basename: input_basename(path)?,
            });
        }
        return Ok(StandaloneInputFormat::LegacyV3Csv);
    }
    Ok(StandaloneInputFormat::LegacyV3Csv)
}

fn open_current_csv_standalone(
    path: &Path,
    stem_string: &str,
    stem: &SessionStem,
) -> Result<NormalizedSession, RecordingError> {
    validate_current_source(stem)?;
    let records = read_current_csv(path, stem.sample_bits())?;
    if let Some(bin_path) = sibling_path(path, "bin") {
        validate_bin_pair(&bin_path, stem.sample_bits(), &records)?;
    }
    // Rows are UTC and carry the time since the start; the filename is local.
    let started_at = match records.first() {
        Some(first) => {
            UtcTimestamp::new(first.timestamp.inner() - first.elapsed.unwrap_or_default())
        }
        None => wall_clock_to_utc(stem.local_start())?,
    };
    let offset = infer_offset(stem.local_start(), started_at.inner(), 60);
    Ok(normalized_from_records(
        stem_string,
        stem,
        records,
        TimestampProvenance::Recorded,
        started_at,
        offset,
    ))
}

fn open_bin_standalone(
    path: &Path,
    stem_string: &str,
    stem: &SessionStem,
) -> Result<NormalizedSession, RecordingError> {
    if let Some(csv_path) = sibling_path(path, "csv") {
        match detect_csv_format(&csv_path)? {
            StandaloneInputFormat::CurrentCsv => {
                return open_current_csv_standalone(&csv_path, stem_string, stem);
            }
            StandaloneInputFormat::LegacyV3Csv => return open_legacy(path),
            StandaloneInputFormat::Bin => unreachable!("CSV cannot be detected as BIN"),
            StandaloneInputFormat::FlatLegacyConcatenation => {
                unreachable!("flat concatenation is classified from its canonical stem")
            }
        }
    }

    validate_current_source(stem)?;
    let mut reader = LegacyBinReader::open(path, stem.sample_bits())?;
    let records = crate::legacy_v3::bin::records_from_bin(stem, &mut reader)?;
    let started_at = wall_clock_to_utc(stem.local_start())?;
    let offset = local_offset_at(started_at.inner())?;
    Ok(normalized_from_records(
        stem_string,
        stem,
        records,
        TimestampProvenance::Estimated,
        started_at,
        Some(offset),
    ))
}

fn validate_bin_pair(
    path: &Path,
    sample_bits: SampleBits,
    records: &[SampleRecord],
) -> Result<(), RecordingError> {
    let mut reader = LegacyBinReader::open(path, sample_bits)?;
    let expected_count = u64::try_from(records.len()).map_err(|_| RecordingError::Corrupt {
        reason: "current csv row count overflow".into(),
    })?;
    if reader.sample_count() != expected_count {
        return Err(RecordingError::Corrupt {
            reason: format!(
                "current csv has {} rows but bin has {} samples",
                records.len(),
                reader.sample_count()
            ),
        });
    }
    for record in records {
        let Some(meta) = reader.read_next()? else {
            return Err(RecordingError::Corrupt {
                reason: "current bin ended before csv rows".into(),
            });
        };
        if meta.index != record.index
            || meta.ones != record.ones
            || Some(meta.byte_offset) != record.byte_offset
            || Some(meta.byte_length) != record.byte_length
        {
            return Err(RecordingError::Corrupt {
                reason: format!(
                    "current csv and bin differ at sample {}",
                    record.index.get()
                ),
            });
        }
    }
    Ok(())
}

fn normalized_from_records(
    stem_string: &str,
    stem: &SessionStem,
    records: Vec<SampleRecord>,
    provenance: TimestampProvenance,
    started_at: UtcTimestamp,
    offset: Option<UtcOffset>,
) -> NormalizedSession {
    NormalizedSession::from_parts(
        NormalizedMeta {
            stem: stem_string.to_owned(),
            source_id: stem.source().clone(),
            source_label: source_label(stem.source().as_str()),
            source_variant: None,
            fold: stem.fold(),
            sample_bits: stem.sample_bits(),
            interval: stem.interval(),
            started_at: Some(started_at),
            completed_at: records.last().map(|record| record.timestamp),
            status: SessionStatus::Completed,
            overrun_count: None,
            provenance,
            local_utc_offset: offset.map(format_offset),
        },
        records,
    )
}

fn validate_current_source(stem: &SessionStem) -> Result<(), RecordingError> {
    if matches!(
        stem.source().as_str(),
        rngkit_core::SOURCE_ID_BITB
            | rngkit_core::SOURCE_ID_TRNG
            | rngkit_core::SOURCE_ID_RDSEED
            | rngkit_core::SOURCE_ID_PSEUDO
    ) {
        Ok(())
    } else {
        Err(RecordingError::UnsupportedVersion {
            reason: format!("standalone input does not support source {}", stem.source()),
        })
    }
}

fn validate_legacy_source(source: &rngkit_core::SourceId) -> Result<(), RecordingError> {
    if matches!(
        source.as_str(),
        rngkit_core::SOURCE_ID_BITB | rngkit_core::SOURCE_ID_TRNG | rngkit_core::SOURCE_ID_PSEUDO
    ) {
        Ok(())
    } else {
        Err(RecordingError::UnsupportedVersion {
            reason: format!("legacy v3 does not include source {source}"),
        })
    }
}

fn source_label(id: &str) -> String {
    match id {
        rngkit_core::SOURCE_ID_BITB => "BitBabbler".into(),
        rngkit_core::SOURCE_ID_TRNG => "TrueRNG v1/v2/v3".into(),
        rngkit_core::SOURCE_ID_RDSEED => "RDSEED".into(),
        rngkit_core::SOURCE_ID_PSEUDO => "PseudoRNG".into(),
        other => other.into(),
    }
}

fn sibling_path(path: &Path, extension: &str) -> Option<PathBuf> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let stem = path.file_stem()?.to_str()?;
    let sibling = parent.join(format!("{stem}.{extension}"));
    sibling.is_file().then_some(sibling)
}

fn file_stem(path: &Path) -> Result<String, RecordingError> {
    path.file_stem()
        .and_then(|value| value.to_str())
        .map(str::to_owned)
        .ok_or_else(|| RecordingError::InvalidName {
            reason: "path is not valid utf-8".into(),
        })
}

fn input_basename(path: &Path) -> Result<String, RecordingError> {
    path.file_name()
        .and_then(|value| value.to_str())
        .map(str::to_owned)
        .ok_or_else(|| RecordingError::InvalidName {
            reason: "path is not valid utf-8".into(),
        })
}
