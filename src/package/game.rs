use glacier_base::encryption::xtea::XteaConfig;
use rpkg_rs::resource::partition_manager::PartitionManager;
use rpkg_rs::resource::pdefs::bond_parser::BondParser;
use rpkg_rs::resource::pdefs::{
    PackageDefinitionError, PackageDefinitionParser, PackageDefinitionSource, PartitionInfo,
};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{LazyLock, Mutex};

/// A game whose packages can be scanned, named by the `game_version` that `scan_packages` is given.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Game {
    /// HITMAN World of Assassination.
    Hm3,
    /// 007 First Light.
    Knt,
    /// The Alpha of Hitman (2016). See `alpha_package`.
    Hm2016Alpha,
}

impl Game {
    /// "HM3", "KNT" or "FL" for 007 First Light, or "HM2016ALPHA" for the Hitman (2016) Alpha, in any case. None for any other name.
    pub fn from_name(name: &str) -> Option<Self> {
        match name.to_ascii_uppercase().as_str() {
            "HM3" => Some(Game::Hm3),
            "KNT" | "FL" => Some(Game::Knt),
            "HM2016ALPHA" => Some(Game::Hm2016Alpha),
            _ => None,
        }
    }

    /// The key thumbs.dat is encrypted with. The Alpha has no thumbs.dat.
    pub fn xtea_config(self) -> XteaConfig {
        match self {
            Game::Hm3 | Game::Hm2016Alpha => XteaConfig::Woa,
            Game::Knt => XteaConfig::Knt,
        }
    }

    /// The partitions a packagedefinition.txt lists, encrypted or not. `alpha_package` reads the Alpha's.
    pub fn read_package_definition(
        self,
        data: Vec<u8>,
    ) -> Result<Vec<PartitionInfo>, PackageDefinitionError> {
        match self {
            Game::Hm3 | Game::Hm2016Alpha => PackageDefinitionSource::HM3(data).read(),
            Game::Knt => BondParser::parse(&data),
        }
    }

    pub fn glacier_game(self) -> glacier_commons::game::GlacierGame {
        match self {
            Game::Hm3 => glacier_commons::game::GlacierGame::H3,
            Game::Knt => glacier_commons::game::GlacierGame::FL,
            Game::Hm2016Alpha => glacier_commons::game::GlacierGame::H1,
        }
    }
}

/// The game each partition manager that `scan_packages` returned was scanned for, and the folder it was given, by the
/// partition manager's address, so that the C functions taking one need no game argument.
static GAMES: LazyLock<Mutex<HashMap<usize, (Game, PathBuf)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

pub fn remember_game(partition_manager: *const PartitionManager, game: Game, folder: PathBuf) {
    GAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(partition_manager as usize, (game, folder));
}

pub fn forget_game(partition_manager: *const PartitionManager) {
    GAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(partition_manager as usize));
}

/// The game `partition_manager` was scanned for: HITMAN World of Assassination unless `remember_game` said otherwise.
pub fn game_of(partition_manager: &PartitionManager) -> Game {
    GAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(partition_manager as *const PartitionManager as usize))
        .map_or(Game::Hm3, |(game, _)| *game)
}

/// The folder `scan_packages` was given for `partition_manager`. None unless `remember_game` was told it.
pub fn folder_of(partition_manager: &PartitionManager) -> Option<PathBuf> {
    GAMES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(partition_manager as *const PartitionManager as usize))
        .map(|(_, folder)| folder.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use glacier_base::encryption::xtea::Xtea;

    #[test]
    fn test_from_name() {
        assert_eq!(Game::from_name("HM3"), Some(Game::Hm3));
        assert_eq!(Game::from_name("knt"), Some(Game::Knt));
        assert_eq!(Game::from_name("FL"), Some(Game::Knt));
        assert_eq!(Game::from_name("HM2016Alpha"), Some(Game::Hm2016Alpha));
        assert_eq!(Game::from_name("HMA"), None);
    }

    #[test]
    fn test_reads_encrypted_first_light_package_definition() {
        let text = "@partition name=super parent=none type=standard patchlevel=9\r\n\
                    [assembly:/_pro/scenes/bricks/gameplay.brick].pc_entitytype\r\n"
            .to_string();
        let encrypted = Xtea::new(XteaConfig::Knt).encrypt_text_file(text).unwrap();
        let partitions = Game::Knt.read_package_definition(encrypted).unwrap();
        assert_eq!(partitions.len(), 1);
        assert_eq!(partitions[0].name.as_deref(), Some("super"));
        assert_eq!(partitions[0].patch_level, 9);
    }
}
