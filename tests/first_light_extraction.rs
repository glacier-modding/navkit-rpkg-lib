//! Extracting 007 First Light resources from a synthetic install: thumbs.dat and packagedefinition.txt encrypted with
//! the game's key, and a chunk0.rpkg in First Light's package layout holding a collision mesh (ALOC), a navmesh (NAVP)
//! and a First Light GFXF.

use glacier_base::encryption::xtea::{Xtea, XteaConfig};
use navkit_rpkg_lib::extract::rpkg_extraction::RpkgExtraction;
use navkit_rpkg_lib::{extract_resources_from_rpkg, free_partition_manager, scan_packages};
use rpkg_rs_2::resource::package_builder::{PackageBuilder, PackageResourceBuilder};
use rpkg_rs_2::resource::pdefs::PartitionId;
use rpkg_rs_2::resource::resource_package::PackageVersion;
use rpkg_rs_2::resource::resource_partition::PatchId;
use rpkg_rs_2::resource::runtime_resource_id::RuntimeResourceID;
use rpkg_rs_2::GlacierGame;
use std::ffi::{c_char, CStr, CString};
use std::fs;
use std::path::{Path, PathBuf};

const ALOC_ID: u64 = 0x00A1_0C00_0000_0001;
const NAVP_ID: u64 = 0x00A1_0C00_0000_0002;
const GFXF_ID: u64 = 0x00A1_0C00_0000_0003;

extern "C" fn log_callback(message: *const c_char) {
    eprintln!("{}", unsafe { CStr::from_ptr(message) }.to_string_lossy());
}

fn hash(id: u64) -> String {
    format!("{id:016X}")
}

fn write_encrypted(path: &Path, text: &str) {
    fs::write(path, Xtea::new(XteaConfig::Knt).encrypt_text_file(text.to_string()).unwrap()).unwrap();
}

/// Writes the install and returns its Retail and Runtime folders.
fn build_first_light_install(root: &Path, resources: &[(u64, &str, Vec<u8>)]) -> (PathBuf, PathBuf) {
    let retail = root.join("Retail");
    let runtime = root.join("Runtime");
    fs::create_dir_all(&retail).unwrap();
    fs::create_dir_all(&runtime).unwrap();
    write_encrypted(&retail.join("thumbs.dat"), "[application]\r\nPROJECT_PATH=..\\\r\nRUNTIME_PATH=Runtime\r\n");
    write_encrypted(
        &runtime.join("packagedefinition.txt"),
        "@partition name=super parent=none type=standard patchlevel=9\r\n",
    );

    let mut builder = PackageBuilder::new_with_patch_id(PartitionId::default(), PatchId::Base, GlacierGame::Knt);
    for (id, resource_type, data) in resources {
        builder.with_resource(
            PackageResourceBuilder::from_memory(RuntimeResourceID::from(*id), resource_type, data.clone(), None, false)
                .unwrap(),
        );
    }
    builder.build_to_file(PackageVersion::RPKGv2, runtime.join("chunk0.rpkg")).unwrap();
    (retail, runtime)
}

fn extract(
    runtime: &Path,
    partition_manager: *const rpkg_rs::resource::partition_manager::PartitionManager,
    output: &Path,
    ids: &[u64],
    resource_type: &str,
) {
    let hashes: Vec<CString> = ids.iter().map(|id| CString::new(hash(*id)).unwrap()).collect();
    let hash_pointers: Vec<*const c_char> = hashes.iter().map(|h| h.as_ptr()).collect();
    let runtime = CString::new(runtime.to_string_lossy().into_owned()).unwrap();
    let output = CString::new(output.to_string_lossy().into_owned()).unwrap();
    let resource_type = CString::new(resource_type).unwrap();
    extract_resources_from_rpkg(
        runtime.as_ptr(),
        hash_pointers.as_ptr(),
        hash_pointers.len(),
        partition_manager,
        output.as_ptr(),
        resource_type.as_ptr(),
        log_callback,
    );
}

#[test]
fn extracts_first_light_collision_meshes_navmeshes_and_gfx() {
    let root = std::env::temp_dir().join(format!("navkit-rpkg-lib-fl-extract-{}", std::process::id()));
    fs::remove_dir_all(&root).ok();
    let aloc: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let navp: Vec<u8> = b"NAVP-test-data".repeat(64);
    let gfx = b"first-light-gfx-payload".to_vec();
    let gfxf = glacier_bin1::serialize(&glacier_bin1::game::fl::SGFxMovieResource {
        gfx_data: gfx.clone(),
        images_filename: Vec::new(),
        images_data: Vec::new(),
    })
    .unwrap();
    let (retail, runtime) = build_first_light_install(
        &root,
        &[(ALOC_ID, "ALOC", aloc.clone()), (NAVP_ID, "NAVP", navp.clone()), (GFXF_ID, "GFXF", gfxf)],
    );

    let retail_c = CString::new(retail.to_string_lossy().into_owned()).unwrap();
    let game = CString::new("KNT").unwrap();
    let partition_manager = scan_packages(retail_c.as_ptr(), game.as_ptr(), log_callback);
    assert!(!partition_manager.is_null(), "the First Light install should be scanned");
    let manager = unsafe { &*partition_manager };
    assert_eq!(manager.partitions.len(), 1, "chunk0 should be mounted");

    let alocs = RpkgExtraction::get_all_resources_hashes_by_type_from_rpkg_files(manager, "ALOC".to_string(), log_callback);
    assert_eq!(alocs, vec![hash(ALOC_ID)], "the package's collision mesh should be listed");

    let output = root.join("output");
    extract(&runtime, partition_manager, &output.join("aloc"), &[ALOC_ID], "ALOC");
    extract(&runtime, partition_manager, &output.join("navp"), &[NAVP_ID], "NAVP");
    extract(&runtime, partition_manager, &output.join("gfx"), &[GFXF_ID], "GFXF");
    free_partition_manager(partition_manager);

    let extracted_aloc = fs::read(output.join("aloc").join(format!("{}.ALOC", hash(ALOC_ID)))).unwrap_or_default();
    let extracted_navp = fs::read(output.join("navp").join(format!("{}.NAVP", hash(NAVP_ID)))).unwrap_or_default();
    let extracted_gfx = fs::read(output.join("gfx").join(format!("{}.GFX", hash(GFXF_ID)))).unwrap_or_default();
    fs::remove_dir_all(&root).ok();

    assert_eq!(extracted_aloc, aloc, "the ALOC should be extracted as it is stored");
    assert_eq!(extracted_navp, navp, "the NAVP should be extracted as it is stored");
    assert_eq!(extracted_gfx, gfx, "the GFX should be read from the First Light GFXF");
}
