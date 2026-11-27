//! Visual baselines: checked-in PNGs compared against fresh shots on the same machine class.

use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use image::{Rgba, RgbaImage};
use serde::{Deserialize, Serialize};

use crate::runner::{ScenarioResult, Status};
use crate::support::{copy_file, write_json_replacing};

const MANIFEST: &str = "manifest.json";

/// A channel may drift by this much before its pixel counts as different.
const CHANNEL_TOLERANCE: u8 = 8;
/// A shot regresses when more than `1 / REGRESSION_DENOMINATOR` (0.1%) of its pixels differ.
const REGRESSION_DENOMINATOR: u64 = 1000;

/// The rendering environment the baselines were captured on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub fingerprint: String,
}

/// The baseline file name for one result: `<scenario-with-dashes>.<theme>.<width>.png`.
#[must_use]
pub fn file_name(result: &ScenarioResult) -> String {
    format!(
        "{}.{}.{}.png",
        result.scenario.replace('/', "-"),
        result.theme,
        result.width
    )
}

/// The outcome of comparing two images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Comparison {
    /// The images have different sizes, so no pixel comparison was made.
    DimensionMismatch {
        baseline: (u32, u32),
        shot: (u32, u32),
    },
    /// A pixel-by-pixel comparison.
    Compared {
        differing: u64,
        total: u64,
        /// The shot dimmed to grey with every differing pixel painted red; only built when a
        /// pixel differs.
        diff: Option<RgbaImage>,
    },
}

impl Comparison {
    /// Whether the shot regresses against the baseline.
    #[must_use]
    pub const fn regressed(&self) -> bool {
        match self {
            Self::DimensionMismatch { .. } => true,
            Self::Compared {
                differing, total, ..
            } => differing.saturating_mul(REGRESSION_DENOMINATOR) > *total,
        }
    }
}

/// Compares `shot` against `baseline` pixel by pixel. Identical shots, the common case, are
/// settled by one byte comparison, and the diff image is only built when a pixel differs.
#[must_use]
pub fn compare(baseline: &RgbaImage, shot: &RgbaImage) -> Comparison {
    if baseline.dimensions() != shot.dimensions() {
        return Comparison::DimensionMismatch {
            baseline: baseline.dimensions(),
            shot: shot.dimensions(),
        };
    }
    let total = u64::from(shot.width()) * u64::from(shot.height());
    if baseline.as_raw() == shot.as_raw() {
        return Comparison::Compared {
            differing: 0,
            total,
            diff: None,
        };
    }
    let differing = baseline
        .pixels()
        .zip(shot.pixels())
        .fold(0_u64, |count, (expected, actual)| {
            count + u64::from(differs(*expected, *actual))
        });
    let diff = (differing > 0).then(|| diff_image(baseline, shot));
    Comparison::Compared {
        differing,
        total,
        diff,
    }
}

/// Whether any channel drifted past [`CHANNEL_TOLERANCE`].
fn differs(expected: Rgba<u8>, actual: Rgba<u8>) -> bool {
    expected
        .0
        .iter()
        .zip(actual.0)
        .any(|(left, right)| left.abs_diff(right) > CHANNEL_TOLERANCE)
}

/// `shot` dimmed to grey with every pixel that differs from `baseline` painted red.
fn diff_image(baseline: &RgbaImage, shot: &RgbaImage) -> RgbaImage {
    let mut diff = RgbaImage::new(shot.width(), shot.height());
    for ((expected, actual), marked) in baseline.pixels().zip(shot.pixels()).zip(diff.pixels_mut())
    {
        *marked = if differs(*expected, *actual) {
            Rgba([255, 0, 0, 255])
        } else {
            let [red, green, blue, _] = actual.0;
            let luma = (u16::from(red) + u16::from(green) + u16::from(blue)) / 3;
            let dimmed = u8::try_from(luma / 4 + 160).unwrap_or(u8::MAX);
            Rgba([dimmed, dimmed, dimmed, 255])
        };
    }
    diff
}

/// How one shot compared with its baseline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineStatus {
    /// Within tolerance.
    Match,
    /// Too many pixels differ, or the size changed.
    Regressed,
    /// No baseline exists yet; reported, not a failure.
    Missing,
    /// The baselines were captured on another fingerprint.
    Skipped,
    /// The baseline was rewritten from this shot.
    Updated,
}

/// One row of the report's `baselines`.
#[derive(Debug, Clone, Serialize)]
pub struct BaselineEntry {
    pub scenario: String,
    pub theme: String,
    pub width: String,
    pub status: BaselineStatus,
    pub shot: PathBuf,
    pub baseline: PathBuf,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub differing_pixels: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total_pixels: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub diff: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

impl BaselineEntry {
    fn new(
        result: &ScenarioResult,
        shot: &Path,
        baseline: PathBuf,
        status: BaselineStatus,
    ) -> Self {
        Self {
            scenario: result.scenario.clone(),
            theme: result.theme.clone(),
            width: result.width.clone(),
            status,
            shot: shot.to_path_buf(),
            baseline,
            differing_pixels: None,
            total_pixels: None,
            diff: None,
            note: None,
        }
    }
}

/// Reads the manifest, or `None` when no baselines were ever recorded.
///
/// # Errors
///
/// Returns an error when the manifest exists but cannot be read or parsed.
pub fn read_manifest(directory: &Path) -> Result<Option<Manifest>> {
    let path = directory.join(MANIFEST);
    match fs::read(&path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .with_context(|| format!("invalid {}", path.display())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error).with_context(|| format!("could not read {}", path.display())),
    }
}

/// Compares every shot in `results` against `directory`.
///
/// # Errors
///
/// Returns an error when a shot, baseline, or diff image cannot be read or written.
pub fn compare_all(
    directory: &Path,
    results: &[ScenarioResult],
    fingerprint: Option<&str>,
) -> Result<Vec<BaselineEntry>> {
    let manifest = read_manifest(directory)?;
    let mut entries = Vec::new();
    for result in results {
        let Some(shot) = &result.shot else { continue };
        let baseline = directory.join(file_name(result));
        let fingerprints_match = matches!(
            (&manifest, fingerprint),
            (Some(manifest), Some(fingerprint)) if manifest.fingerprint == fingerprint
        );
        if manifest.is_some() && !fingerprints_match {
            let mut entry =
                BaselineEntry::new(result, &shot.path, baseline, BaselineStatus::Skipped);
            entry.note = Some(format!(
                "baselines are for {}, this machine is {}",
                manifest
                    .as_ref()
                    .map_or("none", |manifest| manifest.fingerprint.as_str()),
                fingerprint.unwrap_or("unknown")
            ));
            entries.push(entry);
            continue;
        }
        if !baseline.is_file() {
            entries.push(BaselineEntry::new(
                result,
                &shot.path,
                baseline,
                BaselineStatus::Missing,
            ));
            continue;
        }
        entries.push(compare_files(result, &shot.path, baseline)?);
    }
    Ok(entries)
}

fn compare_files(result: &ScenarioResult, shot: &Path, baseline: PathBuf) -> Result<BaselineEntry> {
    let expected = load(&baseline)?;
    let actual = load(shot)?;
    let comparison = compare(&expected, &actual);
    let status = if comparison.regressed() {
        BaselineStatus::Regressed
    } else {
        BaselineStatus::Match
    };
    let mut entry = BaselineEntry::new(result, shot, baseline, status);
    match comparison {
        Comparison::DimensionMismatch { baseline, shot } => {
            entry.note = Some(format!(
                "size changed from {}x{} to {}x{}",
                baseline.0, baseline.1, shot.0, shot.1
            ));
        }
        Comparison::Compared {
            differing,
            total,
            diff,
        } => {
            entry.differing_pixels = Some(differing);
            entry.total_pixels = Some(total);
            if let Some(diff) = diff {
                let path = shot.with_extension("diff.png");
                diff.save(&path)
                    .with_context(|| format!("could not write {}", path.display()))?;
                entry.diff = Some(path);
            }
        }
    }
    Ok(entry)
}

fn load(path: &Path) -> Result<RgbaImage> {
    Ok(image::open(path)
        .with_context(|| format!("could not decode {}", path.display()))?
        .to_rgba8())
}

/// Replaces the baselines for every passing shot in `results` and records `fingerprint`.
/// A failed or errored frame's shot is never recorded as the reference.
///
/// # Errors
///
/// Returns an error when a shot cannot be copied or the manifest cannot be written.
pub fn update_all(
    directory: &Path,
    results: &[ScenarioResult],
    fingerprint: &str,
) -> Result<Vec<BaselineEntry>> {
    let mut entries = Vec::new();
    for result in results {
        if result.status != Status::Pass {
            continue;
        }
        let Some(shot) = &result.shot else { continue };
        let baseline = directory.join(file_name(result));
        copy_file(&shot.path, &baseline)?;
        entries.push(BaselineEntry::new(
            result,
            &shot.path,
            baseline,
            BaselineStatus::Updated,
        ));
    }
    write_json_replacing(
        &directory.join(MANIFEST),
        &Manifest {
            fingerprint: fingerprint.to_owned(),
        },
    )?;
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::{
        BaselineStatus, Comparison, Manifest, compare, compare_all, file_name, read_manifest,
        update_all,
    };
    use crate::runner::{ScenarioResult, Shot, Status};
    use image::{Rgba, RgbaImage};

    fn solid(width: u32, height: u32, value: u8) -> RgbaImage {
        RgbaImage::from_pixel(width, height, Rgba([value, value, value, 255]))
    }

    fn result(shot: Option<Shot>) -> ScenarioResult {
        ScenarioResult {
            scenario: "resources/empty".to_owned(),
            theme: "dark".to_owned(),
            width: "compact".to_owned(),
            status: Status::Pass,
            settled: true,
            failures: Vec::new(),
            a11y_summary: Vec::new(),
            shot,
            logs: Vec::new(),
        }
    }

    #[test]
    fn names_baselines_by_scenario_theme_and_width() {
        assert_eq!(file_name(&result(None)), "resources-empty.dark.compact.png");
    }

    #[test]
    fn small_channel_drift_is_not_a_difference() {
        let comparison = compare(&solid(10, 10, 100), &solid(10, 10, 108));
        assert!(matches!(
            comparison,
            Comparison::Compared {
                differing: 0,
                diff: None,
                ..
            }
        ));
        assert!(!comparison.regressed());
        let comparison = compare(&solid(10, 10, 100), &solid(10, 10, 109));
        assert!(matches!(
            comparison,
            Comparison::Compared {
                differing: 100,
                diff: Some(_),
                ..
            }
        ));
        assert!(comparison.regressed());
    }

    #[test]
    fn identical_shots_build_no_diff() {
        let comparison = compare(&solid(10, 10, 100), &solid(10, 10, 100));
        assert_eq!(
            comparison,
            Comparison::Compared {
                differing: 0,
                total: 100,
                diff: None
            }
        );
    }

    #[test]
    fn regresses_only_above_one_in_a_thousand_pixels() {
        let baseline = solid(100, 100, 0);
        let mut shot = baseline.clone();
        for x in 0..10 {
            shot.put_pixel(x, 0, Rgba([0, 0, 0, 0]));
        }
        let comparison = compare(&baseline, &shot);
        assert!(matches!(
            comparison,
            Comparison::Compared {
                differing: 10,
                total: 10_000,
                ..
            }
        ));
        assert!(!comparison.regressed(), "exactly 0.1% passes");
        shot.put_pixel(10, 0, Rgba([0, 0, 0, 0]));
        let comparison = compare(&baseline, &shot);
        assert!(comparison.regressed(), "11 of 10,000 fails");
        let Comparison::Compared {
            diff: Some(diff), ..
        } = comparison
        else {
            panic!("expected a pixel comparison with a diff");
        };
        assert_eq!(diff.get_pixel(0, 0), &Rgba([255, 0, 0, 255]));
        assert_ne!(diff.get_pixel(50, 50), &Rgba([255, 0, 0, 255]));
    }

    #[test]
    fn a_size_change_regresses() {
        let comparison = compare(&solid(10, 10, 0), &solid(10, 11, 0));
        assert!(matches!(comparison, Comparison::DimensionMismatch { .. }));
        assert!(comparison.regressed());
    }

    #[test]
    fn compares_only_on_the_recorded_fingerprint() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let baselines = temp.path().join("baselines");
        std::fs::create_dir(&baselines)?;
        let shot_path = temp.path().join("resources-empty.dark.compact.png");
        solid(4, 4, 50).save(&shot_path)?;
        let results = [result(Some(Shot {
            path: shot_path,
            width: 4,
            height: 4,
        }))];

        let statuses = |fingerprint| -> anyhow::Result<Vec<BaselineStatus>> {
            Ok(compare_all(&baselines, &results, fingerprint)?
                .into_iter()
                .map(|entry| entry.status)
                .collect())
        };
        assert_eq!(statuses(Some("m3"))?, [BaselineStatus::Missing]);

        let manifest = Manifest {
            fingerprint: "m3".to_owned(),
        };
        std::fs::write(
            baselines.join("manifest.json"),
            serde_json::to_vec(&manifest)?,
        )?;
        assert_eq!(statuses(Some("m4"))?, [BaselineStatus::Skipped]);
        assert_eq!(statuses(Some("m3"))?, [BaselineStatus::Missing]);

        solid(4, 4, 50).save(baselines.join("resources-empty.dark.compact.png"))?;
        assert_eq!(statuses(Some("m3"))?, [BaselineStatus::Match]);

        solid(4, 4, 200).save(baselines.join("resources-empty.dark.compact.png"))?;
        let entries = compare_all(&baselines, &results, Some("m3"))?;
        assert_eq!(entries[0].status, BaselineStatus::Regressed);
        let diff = entries[0].diff.clone();
        assert_eq!(
            diff.as_deref(),
            Some(
                temp.path()
                    .join("resources-empty.dark.compact.diff.png")
                    .as_path()
            )
        );
        assert!(diff.is_some_and(|path| path.is_file()));
        Ok(())
    }

    #[test]
    fn updates_only_passing_shots() -> anyhow::Result<()> {
        let temp = tempfile::tempdir()?;
        let baselines = temp.path().join("baselines");
        let shot = |name: &str| -> anyhow::Result<Shot> {
            let path = temp.path().join(name);
            solid(4, 4, 50).save(&path)?;
            Ok(Shot {
                path,
                width: 4,
                height: 4,
            })
        };
        let passing = result(Some(shot("pass.png")?));
        let failing = ScenarioResult {
            scenario: "resources/search".to_owned(),
            status: Status::Fail,
            ..result(Some(shot("fail.png")?))
        };
        let errored = ScenarioResult {
            scenario: "resources/select".to_owned(),
            status: Status::Error,
            ..result(Some(shot("error.png")?))
        };

        let entries = update_all(&baselines, &[passing, failing, errored], "m3")?;
        assert_eq!(
            entries
                .iter()
                .map(|entry| (entry.scenario.as_str(), entry.status))
                .collect::<Vec<_>>(),
            [("resources/empty", BaselineStatus::Updated)]
        );
        assert!(baselines.join("resources-empty.dark.compact.png").is_file());
        assert!(!baselines.join("resources-search.dark.compact.png").exists());
        assert!(!baselines.join("resources-select.dark.compact.png").exists());
        assert_eq!(
            read_manifest(&baselines)?.map(|manifest| manifest.fingerprint),
            Some("m3".to_owned())
        );
        Ok(())
    }
}
