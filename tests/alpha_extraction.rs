//! Extracting resources from a synthetic install of the Hitman (2016) Alpha: a plain packagedefinition.txt, two chunks and
//! a patch0.rpkg that applies to both, in the Alpha's package layout.

use navkit_rpkg_lib::extract::rpkg_extraction::RpkgExtraction;
use navkit_rpkg_lib::{
    extract_resources_from_rpkg, free_partition_manager, free_string, get_resource_info_json, scan_packages,
};
use rpkg_rs::resource::partition_manager::PartitionManager;
use rpkg_rs::resource::runtime_resource_id::RuntimeResourceID;
use std::ffi::{c_char, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};

const NAVP_ID: u64 = 0x00A1_FA00_0000_0001;
const AIRG_ID: u64 = 0x00A1_FA00_0000_0002;
const TEMP_ID: u64 = 0x00A1_FA00_0000_0003;
const TBLU_ID: u64 = 0x00A1_FA00_0000_0004;

struct Resource {
    id: u64,
    resource_type: &'static str,
    data: &'static [u8],
    references: &'static [u64],
}

extern "C" fn log_callback(message: *const c_char) {
    eprintln!("{}", unsafe { CStr::from_ptr(message) }.to_string_lossy());
}

fn hash(id: u64) -> String {
    format!("{id:016X}")
}

fn alpha_package(resources: &[Resource]) -> Vec<u8> {
    let mut metadata = Vec::new();
    for resource in resources {
        let mut references = Vec::new();
        if !resource.references.is_empty() {
            references.extend((resource.references.len() as u32).to_le_bytes());
            resource.references.iter().for_each(|id| references.extend(id.to_le_bytes()));
            references.extend(resource.references.iter().map(|_| 0u8));
        }
        metadata.extend(resource.resource_type.bytes().rev());
        for value in [references.len() as u32, 0, resource.data.len() as u32, u32::MAX, u32::MAX] {
            metadata.extend(value.to_le_bytes());
        }
        metadata.extend(references);
    }

    let mut package = b"GKPR".to_vec();
    package.extend([0u8; 8]);
    package.extend([0xffu8; 12]);
    package.extend([0u8; 4]);
    for value in [resources.len() as u32, resources.len() as u32 * 16, metadata.len() as u32] {
        package.extend(value.to_le_bytes());
    }
    let mut data_offset = (package.len() + resources.len() * 16 + metadata.len()) as u64;
    for resource in resources {
        package.extend(resource.id.to_le_bytes());
        package.extend(data_offset.to_le_bytes());
        data_offset += resource.data.len() as u64;
    }
    package.extend(metadata);
    resources.iter().for_each(|resource| package.extend(resource.data));
    package
}

fn install(name: &str, patch_level: i32) -> PathBuf {
    let root = std::env::temp_dir().join(format!("navkit-rpkg-lib-alpha-{name}-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let runtime = root.join("Runtime");
    fs::create_dir_all(&runtime).unwrap();
    let resource = |id, resource_type, data, references| Resource { id, resource_type, data, references };
    fs::write(
        runtime.join("packagedefinition.txt"),
        format!("[patchlevel={patch_level}]\r\n[chunk]\r\n[assembly:/a.entity].entitytemplate\r\n[chunk]\r\n"),
    )
    .unwrap();
    fs::write(
        runtime.join("chunk0.rpkg"),
        alpha_package(&[
            resource(TEMP_ID, "TEMP", b"template", &[TBLU_ID]),
            resource(NAVP_ID, "NAVP", b"chunk0 navp", &[]),
        ]),
    )
    .unwrap();
    fs::write(
        runtime.join("chunk1.rpkg"),
        alpha_package(&[resource(TBLU_ID, "TBLU", b"blueprint", &[]), resource(AIRG_ID, "AIRG", b"chunk1 airg", &[])]),
    )
    .unwrap();
    fs::write(
        runtime.join("patch0.rpkg"),
        alpha_package(&[resource(AIRG_ID, "AIRG", b"patched airg", &[])]),
    )
    .unwrap();
    root
}

fn scan(folder: &Path, game: &str) -> *mut PartitionManager {
    let folder = CString::new(folder.to_string_lossy().into_owned()).unwrap();
    let game = CString::new(game).unwrap();
    scan_packages(folder.as_ptr(), game.as_ptr(), log_callback)
}

fn extract(root: &Path, partition_manager: *const PartitionManager, id: u64, resource_type: &str) -> Vec<u8> {
    let hash = hash(id);
    let hash_c = CString::new(hash.as_str()).unwrap();
    let runtime = CString::new(root.join("Runtime").to_string_lossy().into_owned()).unwrap();
    let output = root.join("output");
    let output_c = CString::new(output.to_string_lossy().into_owned()).unwrap();
    let resource_type_c = CString::new(resource_type).unwrap();
    extract_resources_from_rpkg(
        runtime.as_ptr(),
        [hash_c.as_ptr()].as_ptr(),
        1,
        partition_manager,
        output_c.as_ptr(),
        resource_type_c.as_ptr(),
        log_callback,
    );
    fs::read(output.join(format!("{hash}.{resource_type}"))).unwrap_or_default()
}

#[test]
fn extracts_from_chunks_and_the_patch_over_them() {
    let root = install("patched", 0);
    let partition_manager = scan(&root, "HM2016ALPHA");
    assert!(!partition_manager.is_null(), "the Alpha install should be scanned");
    let manager = unsafe { &*partition_manager };

    let airgs = RpkgExtraction::get_all_resources_hashes_by_type_from_rpkg_files(manager, "AIRG".to_string(), log_callback);
    let navp = extract(&root, partition_manager, NAVP_ID, "NAVP");
    let airg = extract(&root, partition_manager, AIRG_ID, "AIRG");
    let (_, latest) = RpkgExtraction::extract_latest_resource(RuntimeResourceID::from(AIRG_ID), manager).unwrap();
    let info = |id| {
        let hash = CString::new(hash(id)).unwrap();
        let json = get_resource_info_json(hash.as_ptr(), partition_manager, log_callback);
        assert!(!json.is_null());
        let value: serde_json::Value = serde_json::from_slice(unsafe { CStr::from_ptr(json) }.to_bytes()).unwrap();
        free_string(json);
        value
    };
    let (temp_info, airg_info) = (info(TEMP_ID), info(AIRG_ID));
    free_partition_manager(partition_manager);
    fs::remove_dir_all(&root).ok();

    assert_eq!(airgs, vec![hash(AIRG_ID)]);
    assert_eq!(navp, b"chunk0 navp");
    assert_eq!(airg, b"patched airg", "patch0 should replace a resource of chunk1");
    assert_eq!(latest, b"patched airg");
    assert_eq!(temp_info["references"][0]["hash"], hash(TBLU_ID));
    assert_eq!(temp_info["references"][0]["type"], "TBLU");
    assert_eq!(temp_info["partition"], "chunk0.rpkg");
    assert_eq!(airg_info["partition"], "patch0.rpkg", "the package should have the name the Alpha gives it");
}

#[test]
fn leaves_out_patches_above_the_patch_level() {
    let root = install("unpatched", -1);
    let partition_manager = scan(&root, "HM2016ALPHA");
    assert!(!partition_manager.is_null());
    let airg = extract(&root, partition_manager, AIRG_ID, "AIRG");
    free_partition_manager(partition_manager);
    fs::remove_dir_all(&root).ok();
    assert_eq!(airg, b"chunk1 airg");
}

#[test]
fn refuses_packages_that_are_not_the_alphas() {
    let root = install("damaged", -1);
    let chunk = root.join("Runtime").join("chunk0.rpkg");
    let package = fs::read(&chunk).unwrap();

    fs::write(&chunk, &package[..0x40]).unwrap();
    let truncated = scan(&root, "HM2016ALPHA");
    // The released game's header has the resource count where the Alpha's has zeros.
    fs::write(&chunk, [b"GKPR".as_slice(), &[1, 0, 0, 0, 20, 0, 0, 0, 24, 0, 0, 0], &[0; 44]].concat()).unwrap();
    let released = scan(&root, "HM2016ALPHA");
    let missing = scan(&root.join("nowhere"), "HM2016ALPHA");
    fs::remove_dir_all(&root).ok();

    assert!(truncated.is_null());
    assert!(released.is_null());
    assert!(missing.is_null());
}
