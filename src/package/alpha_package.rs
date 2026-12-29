//! The resource packages of the Hitman (2016) Alpha, which rpkg-rs does not read. They start with "GKPR" as the released
//! game's do, but have a longer header, offset table entries without a compressed size, as nothing in them is compressed
//! or scrambled, and patches that apply to all chunks: patch0.rpkg instead of chunk0patch1.rpkg.
//!
//! The tables are otherwise the released game's, so a scan writes them in its layout to a temporary folder, without the
//! resources, and mounts those. The resources are read from the Alpha's own packages.

use anyhow::{bail, ensure, Context};
use rpkg_rs::resource::partition_manager::{PartitionManager, PartitionState};
use rpkg_rs::resource::pdefs::{PackageDefinitionSource, PartitionInfo};
use rpkg_rs::resource::resource_info::ResourceInfo;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::package::game_path::find_entry_ignoring_case;

const HEADER_SIZE: usize = 0x28;
/// Where the header has the number of resources and the sizes of the offset and metadata tables.
const COUNTS_OFFSET: usize = 0x1c;
const OFFSET_ENTRY_SIZE: usize = 16;

/// The folder of an install's packages.
pub fn runtime_folder(install_folder: &Path) -> PathBuf {
    find_entry_ignoring_case(install_folder, "Runtime")
}

/// What a packagedefinition.txt says is installed.
#[derive(Debug, PartialEq, Eq)]
struct PackageDefinition {
    chunk_count: usize,
    /// "[patchlevel=0]" is one patch, patch0.rpkg, and "[patchlevel=-1]" none.
    patch_count: usize,
}

impl PackageDefinition {
    fn parse(text: &str) -> anyhow::Result<Self> {
        let mut definition = PackageDefinition { chunk_count: 0, patch_count: 0 };
        for line in text.lines().map(str::trim) {
            if line == "[chunk]" {
                definition.chunk_count += 1;
            } else if let Some(level) = line.strip_prefix("[patchlevel=").and_then(|rest| rest.strip_suffix(']')) {
                let level: i32 = level.parse().with_context(|| format!("Invalid patch level: {level}"))?;
                definition.patch_count = usize::try_from(level.saturating_add(1)).unwrap_or(0);
            }
        }
        ensure!(definition.chunk_count > 0, "packagedefinition.txt lists no chunks");
        Ok(definition)
    }
}

/// The name the Alpha gives a package that is mounted as `mounted_name`.
pub fn original_package_name(mounted_name: &str) -> String {
    mounted_name
        .strip_prefix("chunk0patch")
        .and_then(|rest| rest.strip_suffix(".rpkg"))
        .and_then(|patch| patch.parse::<usize>().ok()?.checked_sub(1))
        .map_or_else(|| mounted_name.to_string(), |patch| format!("patch{patch}.rpkg"))
}

/// The tables of an Alpha package as the released game's package layout has them, each resource still at its offset in
/// the Alpha package.
fn released_tables(package: &Path, is_patch: bool) -> anyhow::Result<Vec<u8>> {
    let mut file = File::open(package)?;
    let file_size = file.metadata()?.len();
    let mut header = [0u8; HEADER_SIZE];
    file.read_exact(&mut header).context("The header is truncated")?;
    let count_at = |index: usize| {
        let offset = COUNTS_OFFSET + index * 4;
        u32::from_le_bytes([header[offset], header[offset + 1], header[offset + 2], header[offset + 3]])
    };
    let (resource_count, offsets_size, metadata_size) = (count_at(0), count_at(1), count_at(2));
    // The released game has the number of resources after the magic.
    let is_alpha = &header[..4] == b"GKPR" && header[4..12].iter().all(|byte| *byte == 0);
    if !is_alpha || u64::from(offsets_size) != u64::from(resource_count) * OFFSET_ENTRY_SIZE as u64 {
        bail!("It is not a package of the Hitman (2016) Alpha");
    }
    let tables_end = HEADER_SIZE as u64 + u64::from(offsets_size) + u64::from(metadata_size);
    ensure!(tables_end <= file_size, "The tables are truncated");

    let mut offsets = vec![0u8; offsets_size as usize];
    file.read_exact(&mut offsets)?;
    let mut metadata = vec![0u8; metadata_size as usize];
    file.read_exact(&mut metadata)?;

    let released_offsets_size = resource_count.checked_mul(20).context("It has too many resources")?;
    let mut tables = Vec::with_capacity(20 + released_offsets_size as usize + metadata.len());
    tables.extend_from_slice(b"GKPR");
    for value in [resource_count, released_offsets_size, metadata_size] {
        tables.extend_from_slice(&value.to_le_bytes());
    }
    if is_patch {
        // The Alpha's patches remove no resources.
        tables.extend_from_slice(&0u32.to_le_bytes());
    }
    for entry in offsets.chunks_exact(OFFSET_ENTRY_SIZE) {
        tables.extend_from_slice(entry);
        // Neither compressed nor scrambled.
        tables.extend_from_slice(&0u32.to_le_bytes());
    }
    tables.extend_from_slice(&metadata);
    Ok(tables)
}

/// A new folder in the temporary folder, removed when dropped.
struct TemporaryFolder(PathBuf);

impl TemporaryFolder {
    fn new() -> std::io::Result<Self> {
        static COUNT: AtomicUsize = AtomicUsize::new(0);
        let name = format!(
            "navkit-rpkg-lib-alpha-{}-{}",
            std::process::id(),
            COUNT.fetch_add(1, Ordering::Relaxed)
        );
        let folder = std::env::temp_dir().join(name);
        fs::create_dir_all(&folder)?;
        Ok(Self(folder))
    }
}

impl Drop for TemporaryFolder {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).ok();
    }
}

/// Mounts the packages in `runtime_folder`. The result lists resources and their references, but `read_resource` has to
/// be used to read them.
pub fn mount(
    runtime_folder: &Path,
    progress_callback: impl FnMut(usize, &PartitionState),
) -> anyhow::Result<PartitionManager> {
    let definition_path = find_entry_ignoring_case(runtime_folder, "packagedefinition.txt");
    let definition = fs::read(&definition_path)
        .with_context(|| format!("Error reading package definition file {definition_path:?}"))?;
    let definition = PackageDefinition::parse(&String::from_utf8_lossy(&definition))?;

    let tables_folder = TemporaryFolder::new().context("Couldn't create a temporary folder")?;
    let write_tables = |mounted_name: String, is_patch: bool| -> anyhow::Result<()> {
        let package = find_entry_ignoring_case(runtime_folder, &original_package_name(&mounted_name));
        // As with the released games, a package that is not installed is skipped.
        if !package.is_file() {
            return Ok(());
        }
        let tables = released_tables(&package, is_patch).with_context(|| format!("Couldn't read {package:?}"))?;
        fs::write(tables_folder.0.join(mounted_name), tables).context("Couldn't write a package's tables")
    };

    let mut partitions = Vec::with_capacity(definition.chunk_count);
    for chunk in 0..definition.chunk_count {
        write_tables(format!("chunk{chunk}.rpkg"), false)?;
        partitions.push(PartitionInfo::from_id(&format!("chunk{chunk}")).context("Invalid chunk")?);
    }
    // Resources are looked up in the first chunk first, so its patches apply to those of all chunks.
    for patch in 1..=definition.patch_count {
        write_tables(format!("chunk0patch{patch}.rpkg"), true)?;
    }
    partitions[0].patch_level = definition.patch_count;

    let mut partition_manager =
        PartitionManager::new(tables_folder.0.clone(), &PackageDefinitionSource::Custom(partitions))?;
    partition_manager.mount_partitions(progress_callback)?;
    ensure!(!partition_manager.partitions.is_empty(), "There are no packages in {runtime_folder:?}");
    Ok(partition_manager)
}

/// Reads a resource from `package`, the Alpha package that `info` is from.
pub fn read_resource(package: &Path, info: &ResourceInfo) -> anyhow::Result<Vec<u8>> {
    let mut file = File::open(package).with_context(|| format!("Couldn't open {package:?}"))?;
    let end = info.data_offset().checked_add(u64::from(info.size()));
    ensure!(
        end.is_some_and(|end| file.metadata().is_ok_and(|metadata| end <= metadata.len())),
        "Resource {} extends beyond the end of {package:?}",
        info.rrid()
    );
    file.seek(SeekFrom::Start(info.data_offset()))?;
    let mut data = vec![0u8; info.size() as usize];
    file.read_exact(&mut data)?;
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_parses_package_definition() {
        let parse = |text| PackageDefinition::parse(text).unwrap();
        assert_eq!(
            parse("[patchlevel=-1]\r\n[chunk]\r\n[assembly:/a.entity].entitytemplate\r\n[chunk]\r\n"),
            PackageDefinition { chunk_count: 2, patch_count: 0 }
        );
        assert_eq!(parse("[patchlevel=0]\n[chunk]\n"), PackageDefinition { chunk_count: 1, patch_count: 1 });
        assert_eq!(parse("[chunk]\n"), PackageDefinition { chunk_count: 1, patch_count: 0 });
        assert!(PackageDefinition::parse("[patchlevel=0]\n").is_err());
        assert!(PackageDefinition::parse("[patchlevel=x]\n[chunk]\n").is_err());
    }

    #[test]
    fn test_original_package_names() {
        assert_eq!(original_package_name("chunk0.rpkg"), "chunk0.rpkg");
        assert_eq!(original_package_name("chunk1.rpkg"), "chunk1.rpkg");
        assert_eq!(original_package_name("chunk0patch1.rpkg"), "patch0.rpkg");
        assert_eq!(original_package_name("chunk0patch12.rpkg"), "patch11.rpkg");
    }
}
