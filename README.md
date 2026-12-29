<div align="center">
  <h1><code>navkit-rpkg-lib</code></h1>
</div>

![Maintenance](https://img.shields.io/badge/maintenance-actively--developed-brightgreen.svg)

`navkit-rpkg-lib` provides functionality to support [NavKit](https://github.com/glacier-modding/NavKit)'s interactions with RPKG files from Hitman: World of Assassination using [`rpkg-rs`](https://github.com/dafitius/rpkg-rs).

## Features

- Parse a NavKit scene file and extract mesh files from the RPKG files for a Hitman scene
- Extract specific resources by their hash from the RPKG files: TEXT as `.TGA`, GFXF as its `.GFX`, and any other type (NAVP, AIRG, CRMD, SCDA, ...) as it is, to `<hash>.<TYPE>`
- Extract GFXF resources as decoded `.swf` files using `extract_resources_from_rpkg`
- Get all hashes of a given type from the RPKG files
- Read the packages of 007 First Light and of the Hitman (2016) Alpha as well, as the `game_version` given to `scan_packages`

## Contributions
Bug reports, PRs and feature requests are welcome.


