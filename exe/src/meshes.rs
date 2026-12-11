//! Embedded RocketSim collision meshes.
//!
//! RocketSim reads `.cmf` collision meshes at runtime. This module embeds the
//! meshes in the backend so the default run does not use the filesystem. The
//! `soccar`, `hoops`, and `dropshot` sets come from `collision_meshes/`.
//! RocketSim uses the `soccar` set for Soccar, Heatseeker, and Snowday.

use std::io;

use rocketsim::GameMode;

/// Build one typed group of embedded mesh file bytes.
///
/// The paths are relative to this source file.
macro_rules! mesh_group {
    ($folder:literal; $($file:literal),+ $(,)?) => {
        [$(
            include_bytes!(concat!("../../collision_meshes/", $folder, "/", $file))
                as &[u8],
        )+]
    };
}

/// The 16 Soccar collision mesh components.
pub static SOCCAR: [&[u8]; 16] = mesh_group!("soccar";
    "mesh_0.cmf",
    "mesh_1.cmf",
    "mesh_2.cmf",
    "mesh_3.cmf",
    "mesh_4.cmf",
    "mesh_5.cmf",
    "mesh_6.cmf",
    "mesh_7.cmf",
    "mesh_8.cmf",
    "mesh_9.cmf",
    "mesh_10.cmf",
    "mesh_11.cmf",
    "mesh_12.cmf",
    "mesh_13.cmf",
    "mesh_14.cmf",
    "mesh_15.cmf",
);

/// The 12 Hoops collision mesh components.
pub static HOOPS: [&[u8]; 12] = mesh_group!("hoops";
    "mesh_0.cmf",
    "mesh_1.cmf",
    "mesh_2.cmf",
    "mesh_3.cmf",
    "mesh_4.cmf",
    "mesh_5.cmf",
    "mesh_6.cmf",
    "mesh_7.cmf",
    "mesh_8.cmf",
    "mesh_9.cmf",
    "mesh_10.cmf",
    "mesh_11.cmf",
);

/// The 2 Dropshot collision mesh components.
pub static DROPSHOT: [&[u8]; 2] = mesh_group!("dropshot";
    "mesh_0.cmf",
    "mesh_1.cmf",
);

/// The mesh byte groups for `rocketsim::init_from_mem`, one per mesh mode.
fn file_map() -> [(GameMode, &'static [&'static [u8]]); 3] {
    [
        (GameMode::Soccar, &SOCCAR),
        (GameMode::Hoops, &HOOPS),
        (GameMode::Dropshot, &DROPSHOT),
    ]
}

/// Initialize RocketSim from the embedded meshes.
///
/// Initialization runs one time per process. Later calls return `Ok(())`
/// without changes. Set `silent` to `false` to enable RocketSim debug logs.
pub fn init(silent: bool) -> io::Result<()> {
    if rocketsim::is_initialized() {
        return Ok(());
    }

    rocketsim::init_from_mem(file_map(), silent)
}
