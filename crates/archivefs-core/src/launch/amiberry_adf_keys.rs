//! Which settings of a person's Amiberry `.uae` profile the ADF route accepts,
//! and which of them reach the scratch configuration.
//!
//! The list is built from the files Amiberry 8.5.0 itself saves (its A500
//! and A1200 defaults, written headless in a scratch profile; see
//! `tests/fixtures/amiberry/`), so an ordinary saved profile is accepted.
//! Every key falls in one class:
//!
//! - **Media**: `floppy0`..`floppy3` and their write protection. Only the
//!   selected disk may be named, in `floppy0`; the route attaches the disk and
//!   its protection itself, so these lines are never copied.
//! - **Must be empty**: a key that would attach a file or start a program
//!   (cartridge, flash or clock file, WHDLoad booter, configuration parts,
//!   printer helper). An empty value is accepted and dropped; any value is
//!   refused as other media.
//! - **ROM board**: the A600/A1200 Gayle IDE and PCMCIA boards Amiberry
//!   saves as `:ENABLED`. That exact value (or empty) is carried; a ROM file
//!   path is refused.
//! - **Kickstart**: validated separately and carried.
//! - **Machine**: chipset, CPU, memory and other emulated hardware. Carried
//!   after the value is checked to be a plain setting word, never a path.
//! - **Carry**: display, sound and input settings on an explicit safe list.
//!   Carried after the same value check.
//! - **Drop**: any other key Amiberry saves (host folders, host devices,
//!   debugger, network, serial and parallel ports, RTG card, API choices).
//!   Accepted with any value and left out, so Amiberry uses its default.
//!
//! A key in none of these classes is refused: it is not something Amiberry
//! writes for a floppy setup (hard disks, CDs, includes, save states, Lua).

/// How the route treats one profile key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyClass {
    Media,
    MustBeEmpty,
    RomBoard,
    Kickstart,
    Machine,
    Carry,
    Drop,
}

pub(super) fn classify(key: &str) -> Option<KeyClass> {
    use KeyClass::*;
    Some(match key {
        "floppy0" | "floppy1" | "floppy2" | "floppy3" | "floppy0wp" | "floppy1wp" | "floppy2wp"
        | "floppy3wp" => Media,
        "flash_file"
        | "cart_file"
        | "rtc_file"
        | "ghostscript_parameters"
        | "config_hardware_path"
        | "config_host_path"
        | "config_all_path"
        | "whdload_filename"
        | "whdload_game_name"
        | "whdload_uuid"
        | "whdload_slave_default"
        | "whdload_slave"
        | "whdload_slave_data_path"
        | "whdload_custom" => MustBeEmpty,
        "pcmcia_mb_rom_file" | "ide_mb_rom_file" => RomBoard,
        "kickstart_rom_file" => Kickstart,
        "chipset_compatible"
        | "chipset"
        | "ntsc"
        | "chipset_refreshrate"
        | "collision_level"
        | "immediate_blits"
        | "display_optimizations"
        | "cpu_model"
        | "cpu_type"
        | "cpu_speed"
        | "cpu_throttle"
        | "cpu_compatible"
        | "cpu_24bit_addressing"
        | "cpu_data_cache"
        | "cpu_multiplier"
        | "cpu_cycle_exact"
        | "cpu_memory_cycle_exact"
        | "blitter_cycle_exact"
        | "cycle_exact"
        | "fpu_model"
        | "fpu_strict"
        | "cachesize"
        | "compfpu"
        | "comp_trustbyte"
        | "comp_trustword"
        | "comp_trustlong"
        | "comp_trustnaddr"
        | "comp_nf"
        | "comp_constjump"
        | "comp_flushmode"
        | "comp_catchfault"
        | "chipmem_size"
        | "bogomem_size"
        | "fastmem_size"
        | "z3mem_size"
        | "z3mem_start"
        | "a3000mem_size"
        | "mbresmem_size"
        | "mem25bit_size"
        | "maprom"
        | "kickshifter"
        | "rtc"
        | "cia_overlay"
        | "cia_todbug"
        | "ksmirror_a8"
        | "pcmcia"
        | "eclocksync"
        | "ide"
        | "df0idhw"
        | "resetwarning"
        | "nr_floppies"
        | "floppy_speed"
        | "floppy0type"
        | "floppy1type"
        | "floppy2type"
        | "floppy3type" => Machine,
        "gfx_width"
        | "gfx_height"
        | "gfx_width_windowed"
        | "gfx_height_windowed"
        | "gfx_fullscreen_amiga"
        | "gfx_lores"
        | "gfx_lores_mode"
        | "gfx_resolution"
        | "gfx_linemode"
        | "gfx_framerate"
        | "gfx_flickerfixer"
        | "gfx_keep_aspect"
        | "gfx_correct_aspect"
        | "gfx_center_horizontal"
        | "gfx_center_vertical"
        | "gfx_vsync"
        | "show_leds"
        | "sound_output"
        | "sound_channels"
        | "sound_frequency"
        | "sound_stereo_separation"
        | "sound_stereo_mixing_delay"
        | "sound_interpol"
        | "sound_filter"
        | "sound_filter_type"
        | "sound_volume"
        | "sound_volume_paula"
        | "floppy_volume"
        | "joyport0"
        | "joyport1"
        | "joyport0mode"
        | "joyport1mode"
        | "joyport0autofire"
        | "joyport1autofire"
        | "kbd_lang"
        | "amiberry.middle_mouse"
        // Display choices EmuWiz itself can set (see `amiga_display.rs`).
        | "amiberry.gfx_correct_aspect"
        | "amiberry.scaling_method"
        | "amiberry.gfx_auto_crop"
        | "gfx_overscanmode"
        | "gfx_filter_autoscale" => Carry,
        "config_description"
        | "config_version"
        | "config_hardware"
        | "config_host"
        | "use_gui"
        | "use_debugger"
        | "amiberry.rom_path"
        | "amiberry.floppy_path"
        | "amiberry.hardfile_path"
        | "amiberry.cd_path"
        | "amiberry.soundcard"
        | "amiberry.soundcardname"
        | "cd_speed"
        | "parallel_on_demand"
        | "serial_on_demand"
        | "serial_hardware_ctsrts"
        | "serial_status"
        | "serial_direct"
        | "scsi"
        | "scsidevice_disable"
        | "uaeserial"
        | "sana2"
        | "bsdsocket_emu"
        | "zz9000_net"
        | "zz9000_int2"
        | "synchronize_clock"
        | "genlock"
        | "parallel_postscript_emulation"
        | "parallel_postscript_detection"
        | "parallel_autoflush"
        | "sound_max_buff"
        | "sound_volume_cd"
        | "sound_volume_ahi"
        | "sound_volume_midi"
        | "sound_volume_genlock"
        | "sound_auto"
        | "sound_stereo_swap_paula"
        | "sound_stereo_swap_ahi"
        | "joyportfriendlyname0"
        | "joyportfriendlyname1"
        | "joyportname0"
        | "joyportname1"
        | "input.config"
        | "input.joymouse_speed_analog"
        | "input.joymouse_speed_digital"
        | "input.joymouse_deadzone"
        | "input.joystick_deadzone"
        | "input.analog_joystick_multiplier"
        | "input.analog_joystick_offset"
        | "input.mouse_speed"
        | "input.autofire_speed"
        | "input.autoswitch"
        | "gfx_display"
        | "gfx_display_rtg"
        | "gfx_x_windowed"
        | "gfx_y_windowed"
        | "gfx_width_fullscreen"
        | "gfx_height_fullscreen"
        | "gfx_refreshrate"
        | "gfx_autoresolution"
        | "gfx_autoresolution_vga"
        | "gfx_backbuffers"
        | "gfx_backbuffers_rtg"
        | "gfx_vsyncmode"
        | "gfx_vsync_picasso"
        | "gfx_vsyncmode_picasso"
        | "gfx_fullscreen_picasso"
        | "gfx_colour_mode"
        | "gfx_blacker_than_black"
        | "gfx_api"
        | "gfx_api_options"
        | "gfxcard_hardware_vblank"
        | "gfxcard_hardware_sprite"
        | "gfxcard_multithread"
        | "gfxcard_zerocopy"
        | "rtg_nocustom"
        | "rtg_modes"
        | "rtg_noautomodes"
        | "debug_mem"
        // Written by a profile saved from Amiberry 8.5's own window (its
        // debugger port); the headless saves the list was built from lack it.
        | "gdb_port"
        | "debugmem_start"
        | "debugmem_size"
        | "log_illegal_mem"
        | "whdload_slave_libraries"
        | "whdload_custom1"
        | "whdload_custom2"
        | "whdload_custom3"
        | "whdload_custom4"
        | "whdload_custom5"
        | "whdload_buttonwait"
        | "whdload_showsplash"
        | "whdload_writecache"
        | "whdload_quit_on_exit" => Drop,
        _ => return None,
    })
}

pub(super) fn setting_allowed(key: &str) -> bool {
    classify(key).is_some()
}

/// A carried value is a plain setting word: letters, digits and `._:+-`,
/// with `/` only inside (`ide=a600/a1200`). Never a path, never `..`.
pub(super) fn plain_value(value: &str) -> bool {
    !value.starts_with(['/', '.', '~'])
        && !value.ends_with('/')
        && !value.contains("..")
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | ':' | '+' | '-' | '/'))
}
