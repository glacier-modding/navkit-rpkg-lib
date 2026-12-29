use crate::package::alpha_package;
use crate::package::game::{folder_of, game_of, Game};
use crate::package::game_path::find_entry_ignoring_case;
use crate::{json_serde::entities_json::EntitiesJson, package::package_scan::PackageScan};
use anyhow::{bail, Context};
use glacier_commons::game::GlacierGame;
use glacier_commons::hash_list::HashList;
use glacier_commons::metadata::ExtendedResourceMetadata;
use glacier_formats::material::MaterialInstance;
use glacier_texture::mipblock::MipblockData;
use glacier_texture::{self, convert, texture_map::TextureMap};
use rpkg_rs::resource::{
    partition_manager::PartitionManager, resource_package::ResourcePackage,
    runtime_resource_id::RuntimeResourceID,
};
use serde::Serialize;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::slice;
use std::thread::{self};
use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

pub struct RpkgExtraction;

/// The extension of the file that a resource of `resource_type` is extracted to. TEXT is converted to a TGA and GFXF to
/// its GFX; every other type is written as it is, so a new type needs no change here. None for a type that is not four
/// letters or digits, which could not be a resource type and could escape the output folder.
fn output_file_extension(resource_type: &str) -> Option<String> {
    match resource_type {
        "TEXT" => Some(".TGA".to_string()),
        "GFXF" => Some(".GFX".to_string()),
        _ if resource_type.len() == 4 && resource_type.bytes().all(|b| b.is_ascii_alphanumeric()) => {
            Some(format!(".{}", resource_type))
        }
        _ => None,
    }
}

fn extract_gfx_from_gfxf(data: &[u8], game: Game) -> anyhow::Result<Vec<u8>> {
    match game {
        Game::Hm3 | Game::Hm2016Alpha => Ok(glacier_bin1::deserialize::<glacier_bin1::game::h3::SGFxMovieResource>(data)
            .context("Failed to deserialize GFXF BIN1 resource")?
            .gfx_data),
        Game::Knt => Ok(glacier_bin1::deserialize::<glacier_bin1::game::fl::SGFxMovieResource>(data)
            .context("Failed to deserialize 007 First Light GFXF BIN1 resource")?
            .gfx_data),
    }
}

impl RpkgExtraction {
    pub const HASH_LIST_VERSION_ENDPOINT: &str =
        "https://github.com/glacier-modding/Hitman-Hashes/releases/latest/download/version";

    pub const HASH_LIST_ENDPOINT: &str =
        "https://github.com/glacier-modding/Hitman-Hashes/releases/latest/download/hash_list.sml";

    pub unsafe fn extract_resources_from_rpkg(
        runtime_folder: String,
        needed_hashes: *const *const c_char,
        needed_hashes_len: usize,
        partition_manager: &PartitionManager,
        output_folder: String,
        resource_type: String,
        log_callback: extern "C" fn(*const c_char),
    ) -> std::ffi::c_int {
        let mut needed_hashes_list = Vec::new();
        if !needed_hashes.is_null() {
            let slice = slice::from_raw_parts(needed_hashes, needed_hashes_len);
            for &ptr in slice {
                if !ptr.is_null() {
                    if let Ok(s) = CStr::from_ptr(ptr).to_str() {
                        needed_hashes_list.push(s.to_string());
                    }
                }
            }
        }
        let Some(file_extension) = output_file_extension(&resource_type) else {
            let msg = std::ffi::CString::new(format!("Invalid resource type: {}", resource_type)).unwrap();
            log_callback(msg.as_ptr());
            return -1;
        };
        let file_extension_ref = &file_extension;
        let game = game_of(partition_manager);
        let resource_count = needed_hashes_list.len();
        let target_num_threads = 10;
        let output_folder_ref = &output_folder;
        let runtime_folder_ref = &runtime_folder;
        let resource_type_ref = &resource_type;
        let msg = std::ffi::CString::new(format!(
            "Creating directory '{}' if it doesn't exist.",
            output_folder
        ))
        .unwrap();
        log_callback(msg.as_ptr());
        if let Err(e) = fs::create_dir_all(output_folder_ref) {
            let msg =
                std::ffi::CString::new(format!("Failed to create resource folder: {}", e)).unwrap();
            log_callback(msg.as_ptr());
            return -1;
        }
        let msg = std::ffi::CString::new(format!(
            "Extracting using {} threads of around {} resources per thread...",
            target_num_threads,
            resource_count / target_num_threads
        ))
        .unwrap();
        log_callback(msg.as_ptr());
        let alocs_or_prims_output_folder_path = PathBuf::from(&output_folder);
        let alocs_or_prims_output_folder_path_ref = &alocs_or_prims_output_folder_path;
        let success = thread::scope(|scope| {
            let mut handles = Vec::new();
            for (chunk_i, chunk) in needed_hashes_list
                .chunks(resource_count.div_ceil(target_num_threads))
                .enumerate()
            {
                handles.push(scope.spawn(move || {
                    let output_folder_path =
                        PathBuf::from(String::from(output_folder_ref));
                    let mut resource_packages: HashMap<String, ResourcePackage> = HashMap::new();
                    let mut chunk_failed = false;

                    // let mut skipped = 0;
                    // let mut extracted = 0;

                    // let msg = std::ffi::CString::new(format!(
                    //     "Thread {} started: {} resources in chunk.",
                    //     chunk_i, chunk.len())
                    // ).unwrap();
                    // log_callback(msg.as_ptr());
                    'resources: for hash in chunk {
                        // let msg = std::ffi::CString::new(format!(
                        //     "Thread {}: Extracting hash {}.",
                        //     chunk_i, hash)
                        // ).unwrap();
                        // log_callback(msg.as_ptr());
                        let runtime_folder_path = PathBuf::from(runtime_folder_ref);

                        let rrid: RuntimeResourceID =
                            match RuntimeResourceID::from_hex_string(hash.as_str()) {
                                Ok(id) => id,
                                Err(_) => {
                                    let msg = std::ffi::CString::new(format!(
                                        "Thread {}: Error getting RRID from hash: {}",
                                        chunk_i, hash.as_str()
                                    ))
                                    .unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                            };
                        let resource_info = match
                            PackageScan::get_resource_info(partition_manager, &rrid) {
                                Some(info) => info,
                                None => {
                                    let msg = std::ffi::CString::new(format!("Thread {}: Error getting resource info for hash: {}", chunk_i, hash.as_str()))
                                    .unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                        };
                        let last_partition = resource_info.last_partition;
                        let package_path_buf = find_entry_ignoring_case(&runtime_folder_path, &last_partition);
                        let package_path = Path::new(&package_path_buf);
                        let output_file_name = hash.clone() + file_extension_ref;
                        let aloc_or_prim_file_path_buf =
                            alocs_or_prims_output_folder_path_ref.join(output_file_name);
                        let aloc_or_prim_file_path_buf = aloc_or_prim_file_path_buf.as_os_str().to_str().unwrap();
                        let aloc_or_prim_file_path = Path::new(aloc_or_prim_file_path_buf);
                        if aloc_or_prim_file_path.exists() {
                            let aloc_or_prim_file_path_metadata = aloc_or_prim_file_path.metadata();
                            if aloc_or_prim_file_path_metadata.unwrap().modified().unwrap() >= package_path.metadata().unwrap().modified().unwrap() {
                                // skipped += 1;
                                continue
                            }
                        }
                        // let msg = std::ffi::CString::new(format!(
                        //     "Thread {}: Extracting hash {}.",
                        //     chunk_i, hash)
                        // ).unwrap();
                        let resource = if game == Game::Hm2016Alpha {
                            alpha_package::read_resource(package_path, &resource_info.last_occurrence)
                        } else {
                            let rpkg = match resource_packages.entry(last_partition.clone()) {
                                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                                std::collections::hash_map::Entry::Vacant(entry) => {
                                    match ResourcePackage::from_file(&package_path_buf) {
                                        Ok(pkg) => entry.insert(pkg),
                                        Err(e) => {
                                            let msg = std::ffi::CString::new(format!("Thread {}: Failed to parse resource package {}: {}", chunk_i, package_path_buf.to_str().unwrap(), e))
                                            .unwrap();
                                            log_callback(msg.as_ptr());
                                            chunk_failed = true;
                                            continue 'resources;
                                        }
                                    }
                                }
                            };
                            rpkg.read_resource(&rrid).map_err(anyhow::Error::from)
                        };
                        let mut resource_contents = match resource {
                            Ok(c) => c,
                            Err(e) => {
                                let msg = std::ffi::CString::new(format!("Thread {} Failed to extract resource {}: {}", chunk_i, hash, e))
                                .unwrap();
                                log_callback(msg.as_ptr());
                                chunk_failed = true;
                                continue 'resources;
                            }
                        };

                        if resource_type_ref == "TEXT" {
                            // Try different game versions until one works
                            // H1 (HM2016) first since it's most likely for older maps. 007 First Light has its own.
                            let game_versions: &[GlacierGame] = match game {
                                Game::Hm3 => &[GlacierGame::H1, GlacierGame::H2, GlacierGame::H3],
                                Game::Knt => &[GlacierGame::FL],
                                Game::Hm2016Alpha => &[GlacierGame::H1],
                            };

                            let mut texture = None;
                            let mut last_error = String::new();

                            for game_version in game_versions {
                                match TextureMap::from_memory(&resource_contents, (*game_version).into()) {
                                    Ok(result) => {
                                        texture = Some(result);
                                        break;
                                    }
                                    Err(e) => {
                                        last_error = e.to_string();
                                    }
                                }
                            }

                            let mut texture = match texture {
                                Some(t) => t,
                                None => {
                                    let msg = std::ffi::CString::new(format!(
                                        "Thread {}: Error building texture for hash {}: {}.",
                                        chunk_i, hash, last_error)
                                    ).unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                            };

                            match RpkgExtraction::get_all_referenced_hashes_by_hash_from_rpkg_files(
                                String::from(hash),
                                partition_manager,
                                log_callback,
                            ){
                                Ok(references) => {
                                    match references.first() {
                                        Some(texd_hash) => {
                                            let (_, texd_data) = match RpkgExtraction::extract_latest_resource(
                                                RuntimeResourceID::from_hex_string(texd_hash.as_str()).unwrap(),
                                                partition_manager,
                                            ) {
                                                Ok(result) => result,
                                                Err(e) => {
                                                    let msg = std::ffi::CString::new(format!(
                                                        "Thread {}: Error getting latest texd data for hash {}: {}.",
                                                        chunk_i, hash, e.to_string())
                                                    ).unwrap();
                                                    log_callback(msg.as_ptr());
                                                    chunk_failed = true;
                                                    continue 'resources;
                                                }
                                            };
                                            // Try different game versions until one works
                                            let mut mipblock = None;
                                            let mut last_mip_error = String::new();

                                            for game_version in game_versions {
                                                match MipblockData::from_memory(&texd_data, (*game_version).into()) {
                                                    Ok(result) => {
                                                        mipblock = Some(result);
                                                        break;
                                                    }
                                                    Err(e) => {
                                                        last_mip_error = e.to_string();
                                                    }
                                                }
                                            }

                                            let mipblock = match mipblock {
                                                Some(m) => m,
                                                None => {
                                                    let msg = std::ffi::CString::new(format!(
                                                        "Thread {}: Error building MipblockData for hash {}: {}.",
                                                        chunk_i, hash, last_mip_error)
                                                    ).unwrap();
                                                    log_callback(msg.as_ptr());
                                                    chunk_failed = true;
                                                    continue 'resources;
                                                }
                                            };
                                            texture.set_mipblock1(mipblock);
                                        },
                                        None => {
                                            let msg = std::ffi::CString::new(format!("Thread {}: No texd for {}", chunk_i, hash))
                                                .unwrap();
                                            log_callback(msg.as_ptr());
                                        }
                                    };
                                }
                                Err(e) =>  {
                                    let msg = std::ffi::CString::new(format!("Thread {}: Failed to get references for {}: {}", chunk_i, hash, e))
                                        .unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                            };
                            resource_contents = match convert::create_tga(&texture)  {
                                Ok(result) => result,
                                Err(e) => {
                                    let msg = std::ffi::CString::new(format!(
                                        "Thread {}: Error creating tga for hash {}: {}.",
                                        chunk_i, hash, e.to_string())
                                    ).unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                            };
                        } else if resource_type_ref == "GFXF" {
                            resource_contents = match extract_gfx_from_gfxf(&resource_contents, game) {
                                Ok(gfx_data) => gfx_data,
                                Err(e) => {
                                    let msg = std::ffi::CString::new(format!(
                                        "Thread {}: Failed to extract GFX data from GFXF resource {}: {}",
                                        chunk_i, hash, e
                                    ))
                                    .unwrap();
                                    log_callback(msg.as_ptr());
                                    chunk_failed = true;
                                    continue 'resources;
                                }
                            };
                        }
                        let resource_file_path_buf =
                            output_folder_path.join(hash.clone() + file_extension_ref);
                        let resource_file_path =
                            resource_file_path_buf.as_os_str().to_str().unwrap();
                        // extracted += 1;

                        if let Err(e) = fs::write(resource_file_path, resource_contents) {
                            let msg =
                                std::ffi::CString::new(format!("File failed to be written: {}", e))
                                    .unwrap();
                            log_callback(msg.as_ptr());
                            chunk_failed = true;
                            continue 'resources;
                        }
                    }

                    // let msg = std::ffi::CString::new(format!(
                    //     "Thread {}: Extracted {} resources. Skipped extraction of {} resources that are newer than their rpkg file.",
                    //     chunk_i, extracted, skipped)
                    // ).unwrap();
                    // log_callback(msg.as_ptr());

                    if chunk_failed {
                        Err(())
                    } else {
                        Ok(())
                    }
                }));
            }

            let mut success = true;
            for thread_handle in handles {
                if let Ok(res) = thread_handle.join() {
                    if res.is_err() {
                        success = false;
                    }
                } else {
                    success = false;
                }
            }
            success
        });

        if success {
            0
        } else {
            -1
        }
    }

    pub fn get_needed_aloc_or_prim_hashes_from_scene(
        scene_nav_json: &EntitiesJson,
        aloc_or_prim_type: String,
    ) -> HashSet<String> {
        let mut aloc_or_prim_hashes: HashSet<String> = HashSet::new();
        let mut needed_hashes: HashSet<String> = HashSet::new();

        for entity in &scene_nav_json.meshes {
            if aloc_or_prim_type == "ALOC" {
                if !entity.aloc_hash.is_empty() {
                    aloc_or_prim_hashes.insert(entity.aloc_hash.clone());
                }
            } else {
                if !entity.prim_hash.is_empty() {
                    aloc_or_prim_hashes.insert(entity.prim_hash.clone());
                }
            }
        }
        for hash in aloc_or_prim_hashes {
            needed_hashes.insert(hash);
        }
        needed_hashes
    }

    pub fn get_hash_list_from_file_or_repo(
        output_folder: String,
        log_callback: extern "C" fn(*const c_char),
    ) -> anyhow::Result<HashList> {
        let msg = std::ffi::CString::new("Loading hash list from file.".to_string())?;
        log_callback(msg.as_ptr());
        let hash_list_path = PathBuf::from(&output_folder).join("hash_list.sml");
        let hash_list = match fs::read(hash_list_path.clone()) {
            Ok(bytes) => serde_smile::from_slice(&bytes).ok(),
            Err(_e) => {
                let msg = std::ffi::CString::new("No hash list file.".to_string())?;
                log_callback(msg.as_ptr());
                None
            }
        };

        if let Ok(response) = reqwest::blocking::get(RpkgExtraction::HASH_LIST_VERSION_ENDPOINT) {
            if let Ok(data) = response.text() {
                let msg = std::ffi::CString::new("Checking latest hash list version.".to_string())?;
                log_callback(msg.as_ptr());
                let new_version = data
                    .trim()
                    .parse::<u32>()
                    .context("Online hash list version wasn't a number")?;

                let current_version = hash_list
                    .as_ref()
                    .map(|h: &HashList| h.version.load(std::sync::atomic::Ordering::Relaxed))
                    .unwrap_or(0);

                if current_version >= new_version {
                    let msg = std::ffi::CString::new("Already have latest hash list.".to_string())?;
                    log_callback(msg.as_ptr());
                    return hash_list.ok_or_else(|| anyhow::anyhow!("Local hash list missing."));
                }

                if let Ok(response) = reqwest::blocking::get(RpkgExtraction::HASH_LIST_ENDPOINT) {
                    if let Ok(data) = response.bytes() {
                        let msg = std::ffi::CString::new(
                            "Newer hash list version found. Downloading.".to_string(),
                        )?;
                        log_callback(msg.as_ptr());
                        let new_hash_list = HashList::from_compressed(&data)?;

                        fs::write(hash_list_path, serde_smile::to_vec(&new_hash_list)?)?;
                        let msg = std::ffi::CString::new(
                            "Finished downloading latest hash list.".to_string(),
                        )?;
                        log_callback(msg.as_ptr());
                        return Ok(new_hash_list);
                    }
                }
            }
        }

        hash_list.ok_or_else(|| anyhow::anyhow!("Failed to retrieve hash list."))
    }

    // From GlacierKit
    pub fn extract_latest_resource(
        resource_id: RuntimeResourceID,
        partition_manager: &PartitionManager,
    ) -> anyhow::Result<(ExtendedResourceMetadata, Vec<u8>)> {
        for partition in &partition_manager.partitions {
            if let Some((info, _)) = partition
                .latest_resources()
                .into_iter()
                .find(|(x, _)| *x.rrid() == resource_id)
            {
                let data = if game_of(partition_manager) == Game::Hm2016Alpha {
                    Self::read_alpha_resource(&resource_id, partition_manager)
                        .with_context(|| format!("Couldn't extract {resource_id}"))?
                } else {
                    partition
                        .read_resource(&resource_id)
                        .with_context(|| format!("Couldn't extract {resource_id} using rpkg-rs"))?
                };
                return Ok((
                    info.try_into()
                        .with_context(|| format!("Couldn't extract resource {resource_id}"))?,
                    data,
                ));
            }
        }

        bail!("Couldn't find {resource_id} in any partition when extracting resource");
    }

    fn read_alpha_resource(
        resource_id: &RuntimeResourceID,
        partition_manager: &PartitionManager,
    ) -> anyhow::Result<Vec<u8>> {
        let folder = folder_of(partition_manager).context("The Alpha's folder is not known")?;
        let resource = PackageScan::get_resource_info(partition_manager, resource_id).context("It has no package")?;
        let package = find_entry_ignoring_case(&alpha_package::runtime_folder(&folder), &resource.last_partition);
        alpha_package::read_resource(&package, &resource.last_occurrence)
    }

    pub fn get_mati_json_by_hash(
        resource_hash: String,
        partition_manager: &PartitionManager,
        log_callback: extern "C" fn(*const c_char),
    ) -> anyhow::Result<String> {
        let msg = std::ffi::CString::new(
            format!("Getting Mati json for {} in Rpkg files.", resource_hash).to_string(),
        )?;
        log_callback(msg.as_ptr());
        let (res_meta, res_data) = RpkgExtraction::extract_latest_resource(
            RuntimeResourceID::from_hex_string(resource_hash.as_str())
                .map_err(|_| anyhow::anyhow!("Invalid resource hash"))?,
            partition_manager,
        )?;

        let material = MaterialInstance::parse(&res_data, &res_meta.core_info)
            .context("Couldn't parse material instance")?;

        let mut buf = Vec::new();
        let formatter = serde_json::ser::PrettyFormatter::with_indent(b"\t");
        let mut ser = serde_json::Serializer::with_formatter(&mut buf, formatter);

        material.serialize(&mut ser)?;

        Ok(String::from_utf8(buf)?)
    }

    pub fn get_all_referenced_hashes_by_hash_from_rpkg_files(
        resource_hash: String,
        partition_manager: &PartitionManager,
        _log_callback: extern "C" fn(*const c_char),
    ) -> anyhow::Result<Vec<String>> {
        // let msg = std::ffi::CString::new(
        //     format!("Getting references for {} in Rpkg files.", resource_hash).to_string(),
        // )?;
        // log_callback(msg.as_ptr());
        // let msg = std::ffi::CString::new(
        //     format!("Converting rrid for {} in Rpkg files.", resource_hash).to_string(),
        // )?;
        // log_callback(msg.as_ptr());
        let rrid = RuntimeResourceID::from_hex_string(resource_hash.as_str())
            .map_err(|_| anyhow::anyhow!("Invalid resource hash"))?;
        // let msg = std::ffi::CString::new(
        //     format!("Getting partitions for {} in Rpkg files.", resource_hash).to_string(),
        // )?;
        // log_callback(msg.as_ptr());
        for partition in &partition_manager.partitions {
            // let msg = std::ffi::CString::new(
            //     format!(
            //         "Checking partition {} for {}.",
            //         partition.partition_info().id,
            //         resource_hash
            //     )
            //     .to_string(),
            // )?;
            // log_callback(msg.as_ptr());
            if let Some((info, _)) = partition
                .latest_resources()
                .into_iter()
                .find(|(x, _)| *x.rrid() == rrid)
            {
                // let msg = std::ffi::CString::new(
                //     format!(
                //         "Found hash {} in partition {}.",
                //         resource_hash,
                //         partition.partition_info().id
                //     )
                //     .to_string(),
                // )?;
                // log_callback(msg.as_ptr());

                let result = info
                    .references()
                    .iter()
                    .map(|(rrid, _)| rrid.to_hex_string())
                    .collect();
                // let msg = std::ffi::CString::new(
                //     format!("Got references for {} in Rpkg files.", resource_hash).to_string(),
                // )?;
                // log_callback(msg.as_ptr());

                return Ok(result);
            }
        }
        bail!("Couldn't find {rrid} in any partition when extracting referenced resource");
    }

    pub fn get_all_resources_hashes_by_type_from_rpkg_files(
        partition_manager: &PartitionManager,
        resource_type: String,
        log_callback: extern "C" fn(*const c_char),
    ) -> Vec<String> {
        let resources: Vec<_> = partition_manager
            .partitions
            .iter()
            .flat_map(|partition| {
                partition
                    .latest_resources()
                    .into_iter()
                    .filter_map(|(resource, _)| {
                        (resource.data_type() == resource_type).then_some(resource)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut resource_hashes: HashSet<String> = HashSet::new();
        resources.iter().for_each(|resource| {
            let rid = resource.rrid();
            resource_hashes.insert(rid.to_hex_string());
        });

        let msg = std::ffi::CString::new(
            format!(
                "Found {} {} Resources in Rpkg files.",
                resource_hashes.len(),
                resource_type
            )
            .to_string(),
        )
        .unwrap();
        log_callback(msg.as_ptr());
        resource_hashes.into_iter().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_gfx_payload_from_gfxf() {
        let payload = b"gfx-data";
        let gfxf = glacier_bin1::serialize(&glacier_bin1::game::h3::SGFxMovieResource {
            gfx_data: payload.to_vec(),
            images_filename: Vec::new(),
            images_data: Vec::new(),
        })
        .unwrap();

        assert_eq!(extract_gfx_from_gfxf(&gfxf, Game::Hm3).unwrap(), payload);
    }

    #[test]
    fn extracts_gfx_payload_from_first_light_gfxf() {
        let payload = b"first-light-gfx";
        let gfxf = glacier_bin1::serialize(&glacier_bin1::game::fl::SGFxMovieResource {
            gfx_data: payload.to_vec(),
            images_filename: vec![ecow::EcoString::from("image1.png")],
            images_data: vec![b"png-data".to_vec()],
        })
        .unwrap();

        assert_eq!(extract_gfx_from_gfxf(&gfxf, Game::Knt).unwrap(), payload);
        assert!(extract_gfx_from_gfxf(&[], Game::Knt).is_err());
    }

    #[test]
    fn rejects_invalid_gfxf_bin1_data() {
        assert!(extract_gfx_from_gfxf(&[], Game::Hm3).is_err());
    }

    #[test]
    fn existing_resource_extensions_are_preserved() {
        for (resource_type, extension) in [
            ("ALOC", ".ALOC"),
            ("PRIM", ".PRIM"),
            ("NAVP", ".NAVP"),
            ("AIRG", ".AIRG"),
            ("CRMD", ".CRMD"),
            ("GFXF", ".GFX"),
            ("TEXT", ".TGA"),
        ] {
            assert_eq!(output_file_extension(resource_type).as_deref(), Some(extension));
        }
    }

    #[test]
    fn any_other_resource_type_is_written_as_it_is() {
        assert_eq!(output_file_extension("SCDA").as_deref(), Some(".SCDA"));
        assert_eq!(output_file_extension("MATI").as_deref(), Some(".MATI"));
        assert_eq!(output_file_extension("XXXX").as_deref(), Some(".XXXX"));
    }

    #[test]
    fn resource_types_that_could_not_be_a_type_are_refused() {
        for resource_type in ["", "SCD", "SCDAS", "../A", "A/B.", "SC A"] {
            assert_eq!(output_file_extension(resource_type), None, "{resource_type}");
        }
    }

    #[test]
    fn test_extract_gfx_from_gfxf_with_images() {
        let gfxf = glacier_bin1::serialize(&glacier_bin1::game::h3::SGFxMovieResource {
            gfx_data: b"test-gfx".to_vec(),
            images_filename: vec![ecow::EcoString::from("image1.png")],
            images_data: vec![b"png-data".to_vec()],
        })
        .unwrap();

        let result = extract_gfx_from_gfxf(&gfxf, Game::Hm3).unwrap();
        assert_eq!(result, b"test-gfx");
    }

    #[test]
    fn test_extract_gfx_from_gfxf_empty_data() {
        let gfxf = glacier_bin1::serialize(&glacier_bin1::game::h3::SGFxMovieResource {
            gfx_data: Vec::new(),
            images_filename: Vec::new(),
            images_data: Vec::new(),
        })
        .unwrap();

        let result = extract_gfx_from_gfxf(&gfxf, Game::Hm3).unwrap();
        assert_eq!(result, b"");
    }

    #[test]
    fn test_get_needed_aloc_hashes_from_scene() {
        let json_data = r#"{
            "meshes": [
                {"alocHash": "hash1", "primHash": "prim1", "entity": {"id": "1", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}},
                {"alocHash": "hash2", "primHash": "prim2", "entity": {"id": "2", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}}
            ],
            "pfBoxes": [],
            "pfSeedPoints": []
        }"#;

        let nav_json: EntitiesJson = serde_json::from_str(json_data).unwrap();
        let hashes = RpkgExtraction::get_needed_aloc_or_prim_hashes_from_scene(&nav_json, "ALOC".to_string());

        assert_eq!(hashes.len(), 2);
        assert!(hashes.contains("hash1"));
        assert!(hashes.contains("hash2"));
    }

    #[test]
    fn test_get_needed_prim_hashes_from_scene() {
        let json_data = r#"{
            "meshes": [
                {"alocHash": "aloc1", "primHash": "prim1", "entity": {"id": "1", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}},
                {"alocHash": "aloc2", "primHash": "prim2", "entity": {"id": "2", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}}
            ],
            "pfBoxes": [],
            "pfSeedPoints": []
        }"#;

        let nav_json: EntitiesJson = serde_json::from_str(json_data).unwrap();
        let hashes = RpkgExtraction::get_needed_aloc_or_prim_hashes_from_scene(&nav_json, "PRIM".to_string());

        assert_eq!(hashes.len(), 2);
        assert!(hashes.contains("prim1"));
        assert!(hashes.contains("prim2"));
    }

    #[test]
    fn test_get_needed_hashes_empty_scene() {
        let json_data = r#"{
            "meshes": [],
            "pfBoxes": [],
            "pfSeedPoints": []
        }"#;

        let nav_json: EntitiesJson = serde_json::from_str(json_data).unwrap();
        let hashes = RpkgExtraction::get_needed_aloc_or_prim_hashes_from_scene(&nav_json, "ALOC".to_string());

        assert_eq!(hashes.len(), 0);
    }

    #[test]
    fn test_get_needed_hashes_with_empty_strings() {
        let json_data = r#"{
            "meshes": [
                {"alocHash": "", "primHash": "", "entity": {"id": "1", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}},
                {"alocHash": "hash1", "primHash": "prim1", "entity": {"id": "2", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}}
            ],
            "pfBoxes": [],
            "pfSeedPoints": []
        }"#;

        let nav_json: EntitiesJson = serde_json::from_str(json_data).unwrap();
        let aloc_hashes = RpkgExtraction::get_needed_aloc_or_prim_hashes_from_scene(&nav_json, "ALOC".to_string());

        assert_eq!(aloc_hashes.len(), 1);
        assert!(aloc_hashes.contains("hash1"));
    }

    #[test]
    fn test_get_needed_hashes_with_duplicates() {
        let json_data = r#"{
            "meshes": [
                {"alocHash": "hash1", "primHash": "prim1", "entity": {"id": "1", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}},
                {"alocHash": "hash1", "primHash": "prim1", "entity": {"id": "2", "position": {"x": 0.0, "y": 0.0, "z": 0.0}, "rotation": {"x": 0.0, "y": 0.0, "z": 0.0, "w": 1.0}, "scale": {"type": "uniform", "data": {"x": 1.0, "y": 1.0, "z": 1.0}}}}
            ],
            "pfBoxes": [],
            "pfSeedPoints": []
        }"#;

        let nav_json: EntitiesJson = serde_json::from_str(json_data).unwrap();
        let aloc_hashes = RpkgExtraction::get_needed_aloc_or_prim_hashes_from_scene(&nav_json, "ALOC".to_string());

        // HashSet should deduplicate
        assert_eq!(aloc_hashes.len(), 1);
        assert!(aloc_hashes.contains("hash1"));
    }
}
