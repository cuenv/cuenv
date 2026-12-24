//! Checks that a release binary runs without the machine that built it.
//!
//! A binary built inside Nix links against `/nix/store`: its ELF interpreter
//! is a store path, its RPATH points into the store, or a Mach-O load command
//! names a store dylib. Such a binary runs only where that store path exists.
//! This module reads the binary's headers and reports every reference that is
//! not a system library, so a release can refuse to publish it.
//!
//! The headers are read, not searched for bytes: a binary may carry the text
//! `/nix/store` as a string constant (a Go toolchain's baked-in `GOROOT`, a
//! program that looks for Nix paths) and still link only to system libraries.

use crate::artifact::Target;
use goblin::elf::Elf;
use goblin::mach::{Mach, MachO, SingleArch};
use std::fmt;

/// ELF interpreters of the platforms cuenv releases for, and musl's.
const SYSTEM_INTERPRETERS: [&str; 3] = [
    "/lib64/ld-linux-x86-64.so.2",
    "/lib/ld-linux-aarch64.so.1",
    "/lib/ld-musl-",
];

/// Where a Mach-O binary may find dynamic libraries.
const SYSTEM_DYLIB_PREFIXES: [&str; 2] = ["/usr/lib/", "/System/Library/"];

/// One way a binary depends on the machine that built it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Violation(String);

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Reads `bytes` as a release binary and lists what makes it non-portable.
///
/// An empty list means the binary links only to system libraries.
///
/// # Errors
///
/// Returns the reason when `bytes` is not an ELF or Mach-O executable.
pub fn portability_violations(bytes: &[u8]) -> Result<Vec<Violation>, String> {
    if bytes.starts_with(b"\x7fELF") {
        let elf =
            Elf::parse(bytes).map_err(|e| format!("cannot read the binary's ELF headers: {e}"))?;
        return Ok(elf_violations(&elf));
    }
    match Mach::parse(bytes).map_err(|_| "not an ELF or Mach-O executable".to_string())? {
        Mach::Binary(macho) => Ok(macho_violations(&macho)),
        Mach::Fat(fat) => {
            let mut violations = Vec::new();
            for index in 0..fat.narches {
                match fat
                    .get(index)
                    .map_err(|e| format!("cannot read a slice of the universal binary: {e}"))?
                {
                    SingleArch::MachO(macho) => violations.extend(macho_violations(&macho)),
                    SingleArch::Archive(_) => {
                        return Err("a slice of the universal binary is an archive".to_string());
                    }
                }
            }
            Ok(violations)
        }
    }
}

/// Refuses a binary that is not portable.
///
/// `label` names the binary in the error, such as a path or a release asset.
///
/// # Errors
///
/// Returns an artifact error listing every reference that ties `bytes` to the
/// machine that built it, or saying why the headers cannot be read.
pub fn ensure_portable(bytes: &[u8], label: &str) -> crate::error::Result<()> {
    match portability_violations(bytes) {
        Ok(violations) if violations.is_empty() => Ok(()),
        Ok(violations) => Err(crate::error::Error::artifact(
            format!(
                "{label} is not portable and would not run on other machines: {}",
                violations
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            ),
            None,
        )),
        Err(reason) => Err(crate::error::Error::artifact(
            format!("{label} cannot be checked for portability: {reason}"),
            None,
        )),
    }
}

/// What a `target` needs, in words, for the refusal.
const fn wanted(target: Target) -> &'static str {
    match target {
        Target::LinuxX64 => "an x86-64 Linux ELF executable",
        Target::LinuxArm64 => "an arm64 Linux ELF executable",
        Target::DarwinArm64 => "an arm64 macOS Mach-O executable",
    }
}

fn is_arm64_macho_executable(macho: &MachO<'_>) -> bool {
    const CPU_TYPE_ARM64: u32 = 0x0100_000c;
    const MH_EXECUTE: u32 = 2;
    macho.header.cputype == CPU_TYPE_ARM64 && macho.header.filetype == MH_EXECUTE
}

/// Reads the ELF headers: the CPU and that the file is an executable.
fn elf_is_built_for(bytes: &[u8], target: Target) -> Result<(), String> {
    const EM_X86_64: u16 = 62;
    const EM_AARCH64: u16 = 183;
    const ET_EXEC: u16 = 2;
    const ET_DYN: u16 = 3;

    let elf =
        Elf::parse(bytes).map_err(|e| format!("cannot read the binary's ELF headers: {e}"))?;
    let machine = elf.header.e_machine;
    let expected = match target {
        Target::LinuxX64 => EM_X86_64,
        Target::LinuxArm64 => EM_AARCH64,
        Target::DarwinArm64 => {
            return Err(format!(
                "it is an ELF binary, but {} needs {}",
                target.short_id(),
                wanted(target)
            ));
        }
    };
    if machine != expected {
        return Err(format!(
            "it is an ELF binary for machine {machine}, but {} needs {}",
            target.short_id(),
            wanted(target)
        ));
    }
    if !matches!(elf.header.e_type, ET_EXEC | ET_DYN) {
        return Err("it is an ELF file that is not an executable".to_string());
    }
    Ok(())
}

/// The CPU and executable format a `target` needs, as the headers state them.
fn target_is_built_for(bytes: &[u8], target: Target) -> Result<(), String> {
    if bytes.starts_with(b"\x7fELF") {
        return elf_is_built_for(bytes, target);
    }
    let found = match Mach::parse(bytes).map_err(|_| "not an ELF or Mach-O executable".to_string())?
    {
        Mach::Binary(macho) => is_arm64_macho_executable(&macho),
        Mach::Fat(fat) => (0..fat.narches).any(|index| {
            matches!(fat.get(index), Ok(SingleArch::MachO(macho)) if is_arm64_macho_executable(&macho))
        }),
    };
    if found && target == Target::DarwinArm64 {
        Ok(())
    } else {
        Err(format!(
            "it is a Mach-O binary, but {} needs {}",
            target.short_id(),
            wanted(target)
        ))
    }
}

/// Refuses a binary that cannot be what its release asset says it is: a Linux
/// binary under a macOS name, or the wrong CPU, would publish under a platform
/// it does not run on.
///
/// # Errors
///
/// Returns an artifact error naming `label` and the platform it was filed
/// under when the headers say another.
pub fn ensure_built_for(bytes: &[u8], target: Target, label: &str) -> crate::error::Result<()> {
    target_is_built_for(bytes, target).map_err(|reason| {
        crate::error::Error::artifact(
            format!("{label} is not a {} binary: {reason}", target.short_id()),
            None,
        )
    })
}

fn elf_violations(elf: &Elf<'_>) -> Vec<Violation> {
    let mut violations = Vec::new();
    if let Some(interpreter) = elf.interpreter
        && !SYSTEM_INTERPRETERS
            .iter()
            .any(|system| interpreter.starts_with(system))
    {
        violations.push(Violation(format!(
            "ELF interpreter is {interpreter}, not a system loader"
        )));
    }
    for path in elf.rpaths.iter().chain(&elf.runpaths) {
        // A search path is a list; any entry outside the system is a leak.
        if path
            .split(':')
            .any(|entry| !entry.is_empty() && !is_system_search_path(entry))
        {
            violations.push(Violation(format!("RPATH/RUNPATH is {path}")));
        }
    }
    for library in &elf.libraries {
        if library.contains('/') {
            violations.push(Violation(format!(
                "needs the library {library} by path, not by soname"
            )));
        }
    }
    violations
}

fn is_system_search_path(entry: &str) -> bool {
    matches!(
        entry,
        "$ORIGIN" | "/lib" | "/lib64" | "/usr/lib" | "/usr/lib64"
    )
}

fn macho_violations(macho: &MachO<'_>) -> Vec<Violation> {
    let mut violations = Vec::new();
    // The first entry of `libs` is the binary itself ("self").
    for library in macho.libs.iter().filter(|library| **library != "self") {
        if !SYSTEM_DYLIB_PREFIXES
            .iter()
            .any(|prefix| library.starts_with(prefix))
        {
            violations.push(Violation(format!(
                "links {library}, which is not a system library"
            )));
        }
    }
    for rpath in &macho.rpaths {
        violations.push(Violation(format!("has the RPATH {rpath}")));
    }
    violations
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    const ELF_HEADER_LEN: u16 = 64;
    const ELF_PHDR_LEN: u16 = 56;

    /// An ELF string table holding `strings`, and the offset of each string.
    fn string_table(strings: &[&str]) -> (Vec<u8>, Vec<u64>) {
        let mut table = vec![0_u8];
        let offsets = strings
            .iter()
            .map(|text| {
                let offset = table.len() as u64;
                table.extend_from_slice(text.as_bytes());
                table.push(0);
                offset
            })
            .collect();
        (table, offsets)
    }

    /// An ELF64 header for an x86-64 executable with `phnum` program headers.
    fn elf_header(phnum: u16) -> Vec<u8> {
        let mut out = vec![0x7f, b'E', b'L', b'F', 2, 1, 1, 0];
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&2_u16.to_le_bytes()); // ET_EXEC
        out.extend_from_slice(&62_u16.to_le_bytes()); // EM_X86_64
        out.extend_from_slice(&1_u32.to_le_bytes());
        out.extend_from_slice(&0_u64.to_le_bytes()); // entry
        out.extend_from_slice(&u64::from(ELF_HEADER_LEN).to_le_bytes()); // phoff
        out.extend_from_slice(&0_u64.to_le_bytes()); // shoff
        out.extend_from_slice(&0_u32.to_le_bytes());
        out.extend_from_slice(&ELF_HEADER_LEN.to_le_bytes());
        out.extend_from_slice(&ELF_PHDR_LEN.to_le_bytes());
        out.extend_from_slice(&phnum.to_le_bytes());
        out.extend_from_slice(&[0; 6]); // shentsize, shnum, shstrndx
        out
    }

    /// A program header of `kind` covering `size` bytes at `offset`.
    fn elf_program_header(kind: u32, offset: usize, size: usize) -> Vec<u8> {
        let mut out = kind.to_le_bytes().to_vec();
        out.extend_from_slice(&4_u32.to_le_bytes()); // PF_R
        for value in [offset, offset, offset, size, size, 8] {
            out.extend_from_slice(&(value as u64).to_le_bytes());
        }
        out
    }

    /// A minimal 64-bit little-endian x86-64 ELF executable with the given
    /// interpreter, needed libraries and run path. Just enough for the headers
    /// to parse: one load segment over the file, an interpreter segment and a
    /// dynamic segment.
    pub fn elf(interpreter: Option<&str>, needed: &[&str], runpath: Option<&str>) -> Vec<u8> {
        let phnum: u16 = if interpreter.is_some() { 3 } else { 2 };
        let interp_offset =
            usize::from(ELF_HEADER_LEN) + usize::from(ELF_PHDR_LEN) * usize::from(phnum);
        let interp = interpreter.map_or_else(Vec::new, |path| [path.as_bytes(), &[0]].concat());

        let names: Vec<&str> = needed.iter().copied().chain(runpath).collect();
        let (strings, offsets) = string_table(&names);
        let dynamic_offset = (interp_offset + interp.len()).next_multiple_of(8);
        let mut entries: Vec<(u64, u64)> = offsets
            .iter()
            .enumerate()
            .map(|(index, offset)| (if index < needed.len() { 1 } else { 29 }, *offset))
            .collect();
        let entries_len = (entries.len() + 3) * 16;
        let strtab_offset = dynamic_offset + entries_len;
        entries.extend([
            (5, strtab_offset as u64),
            (10, strings.len() as u64),
            (0, 0),
        ]);
        let total = strtab_offset + strings.len();

        let mut out = elf_header(phnum);
        out.extend(elf_program_header(1, 0, total)); // PT_LOAD over the whole file
        if interpreter.is_some() {
            out.extend(elf_program_header(3, interp_offset, interp.len())); // PT_INTERP
        }
        out.extend(elf_program_header(2, dynamic_offset, entries_len)); // PT_DYNAMIC
        out.extend_from_slice(&interp);
        out.resize(dynamic_offset, 0);
        for (tag, value) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend_from_slice(&strings);
        out
    }

    /// A portable executable for `target`: the right CPU and format.
    pub fn binary_for(target: Target) -> Vec<u8> {
        match target {
            Target::LinuxX64 => elf(None, &[], None),
            Target::LinuxArm64 => {
                let mut bytes = elf(None, &[], None);
                bytes[18..20].copy_from_slice(&183_u16.to_le_bytes()); // EM_AARCH64
                bytes
            }
            Target::DarwinArm64 => macho(&["/usr/lib/libSystem.B.dylib"], &[]),
        }
    }

    /// A minimal 64-bit arm64 Mach-O executable with the given dylibs and rpaths.
    pub fn macho(dylibs: &[&str], rpaths: &[&str]) -> Vec<u8> {
        fn command(kind: u32, fixed: &[u8], text: &str) -> Vec<u8> {
            let size = (8 + fixed.len() + text.len() + 1).next_multiple_of(8);
            let mut bytes = Vec::new();
            bytes.extend_from_slice(&kind.to_le_bytes());
            bytes.extend_from_slice(&u32::try_from(size).unwrap().to_le_bytes());
            bytes.extend_from_slice(fixed);
            bytes.extend_from_slice(text.as_bytes());
            bytes.resize(size, 0);
            bytes
        }
        let mut commands = Vec::new();
        let mut count = 0_u32;
        for dylib in dylibs {
            // name offset (24), timestamp, current and compatibility versions
            let mut fixed = 24_u32.to_le_bytes().to_vec();
            fixed.extend_from_slice(&[0; 12]);
            commands.extend(command(0xc, &fixed, dylib));
            count += 1;
        }
        for rpath in rpaths {
            commands.extend(command(0x8000_001c, &12_u32.to_le_bytes(), rpath));
            count += 1;
        }
        let mut out = Vec::new();
        for value in [
            0xfeed_facf_u32,
            0x0100_000c,
            0,
            2,
            count,
            u32::try_from(commands.len()).unwrap(),
            0,
            0,
        ] {
            out.extend_from_slice(&value.to_le_bytes());
        }
        out.extend(commands);
        out
    }

    fn messages(bytes: &[u8]) -> Vec<String> {
        portability_violations(bytes)
            .unwrap()
            .iter()
            .map(ToString::to_string)
            .collect()
    }

    #[test]
    fn a_system_linked_elf_is_portable() {
        let binary = elf(
            Some("/lib64/ld-linux-x86-64.so.2"),
            &["libc.so.6", "libm.so.6"],
            None,
        );
        assert_eq!(messages(&binary), Vec::<String>::new());
    }

    #[test]
    fn a_static_elf_without_an_interpreter_is_portable() {
        assert_eq!(messages(&elf(None, &[], None)), Vec::<String>::new());
    }

    #[test]
    fn a_nix_interpreter_is_refused() {
        let binary = elf(
            Some("/nix/store/abc-glibc-2.40/lib/ld-linux-x86-64.so.2"),
            &["libc.so.6"],
            None,
        );
        assert_eq!(
            messages(&binary),
            [
                "ELF interpreter is /nix/store/abc-glibc-2.40/lib/ld-linux-x86-64.so.2, not a system loader"
            ]
        );
    }

    #[test]
    fn a_nix_runpath_and_a_library_by_path_are_refused() {
        let binary = elf(
            Some("/lib64/ld-linux-x86-64.so.2"),
            &["/nix/store/abc-openssl/lib/libssl.so.3"],
            Some("/nix/store/abc-glibc-2.40/lib:$ORIGIN"),
        );
        let found = messages(&binary);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found.iter().any(|m| m.contains("RPATH/RUNPATH")));
        assert!(found.iter().any(|m| m.contains("by path")));
    }

    #[test]
    fn a_macho_linking_only_system_libraries_is_portable() {
        let binary = macho(
            &["/usr/lib/libSystem.B.dylib", "/usr/lib/libiconv.2.dylib"],
            &[],
        );
        assert_eq!(messages(&binary), Vec::<String>::new());
    }

    #[test]
    fn a_macho_linking_a_nix_dylib_or_rpath_is_refused() {
        let binary = macho(
            &[
                "/usr/lib/libSystem.B.dylib",
                "/nix/store/abc-libiconv/lib/libiconv.2.dylib",
            ],
            &["/nix/store/abc-libiconv/lib"],
        );
        let found = messages(&binary);
        assert_eq!(found.len(), 2, "{found:?}");
        assert!(found[0].contains("/nix/store/abc-libiconv/lib/libiconv.2.dylib"));
        assert!(found[1].contains("RPATH"));
    }

    #[test]
    fn ensure_portable_names_the_binary_and_every_leak() {
        let binary = elf(Some("/nix/store/abc-glibc/lib/ld.so"), &[], None);
        let error = ensure_portable(&binary, "cuenv-linux-x64")
            .unwrap_err()
            .to_string();
        assert!(error.contains("cuenv-linux-x64 is not portable"), "{error}");
        assert!(error.contains("/nix/store/abc-glibc/lib/ld.so"), "{error}");
        assert!(ensure_portable(&elf(None, &[], None), "ok").is_ok());
    }

    #[test]
    fn a_binary_is_accepted_only_for_the_platform_it_was_built_for() {
        let all = [Target::LinuxX64, Target::LinuxArm64, Target::DarwinArm64];
        for built_for in all {
            let binary = binary_for(built_for);
            for under in all {
                let verdict = ensure_built_for(&binary, under, "cuenv");
                assert_eq!(
                    verdict.is_ok(),
                    built_for == under,
                    "{} filed under {}: {verdict:?}",
                    built_for.short_id(),
                    under.short_id()
                );
            }
        }
    }

    #[test]
    fn the_refusal_names_the_platform_the_binary_was_filed_under() {
        let error = ensure_built_for(&binary_for(Target::LinuxX64), Target::DarwinArm64, "dist/x")
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("dist/x is not a darwin-arm64 binary"),
            "{error}"
        );
        assert!(error.contains("arm64 macOS Mach-O"), "{error}");
    }

    #[test]
    fn text_that_is_not_an_executable_is_refused() {
        assert!(portability_violations(b"#!/bin/sh\necho hi\n").is_err());
    }

    #[test]
    fn search_paths_outside_the_system_are_leaks() {
        assert!(is_system_search_path("$ORIGIN"));
        assert!(is_system_search_path("/usr/lib64"));
        assert!(!is_system_search_path("/nix/store/abc-glibc-2.40/lib"));
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;

        const SYSTEM_LOADERS: [&str; 3] = [
            "/lib64/ld-linux-x86-64.so.2",
            "/lib/ld-linux-aarch64.so.1",
            "/lib/ld-musl-x86_64.so.1",
        ];

        /// A store path as Nix writes it: a hash, a name and a file inside.
        fn store_path() -> impl Strategy<Value = String> {
            (
                "[a-z0-9]{32}",
                "[a-z][a-z0-9._-]{0,15}",
                "[a-z0-9./_-]{0,24}",
            )
                .prop_map(|(hash, name, tail)| format!("/nix/store/{hash}-{name}/{tail}"))
        }

        fn soname() -> impl Strategy<Value = String> {
            ("[a-z]{1,8}", 0_u8..10).prop_map(|(stem, major)| format!("lib{stem}.so.{major}"))
        }

        fn system_loader() -> impl Strategy<Value = &'static str> {
            proptest::sample::select(SYSTEM_LOADERS.to_vec())
        }

        fn system_dylib() -> impl Strategy<Value = String> {
            (
                prop_oneof![Just("/usr/lib/"), Just("/System/Library/Frameworks/")],
                "[A-Za-z]{1,10}",
            )
                .prop_map(|(dir, name)| format!("{dir}{name}.dylib"))
        }

        proptest! {
            #![proptest_config(ProptestConfig::with_cases(256))]

            #[test]
            fn an_elf_with_only_system_dependencies_is_portable(
                loader in system_loader(),
                needed in proptest::collection::vec(soname(), 0..6),
                runpath in proptest::option::of(Just("$ORIGIN:/usr/lib")),
            ) {
                let needed: Vec<&str> = needed.iter().map(String::as_str).collect();
                let binary = elf(Some(loader), &needed, runpath);
                prop_assert_eq!(messages(&binary), Vec::<String>::new());
            }

            #[test]
            fn an_elf_interpreter_in_the_store_is_always_refused(
                path in store_path(),
                needed in proptest::collection::vec(soname(), 0..4),
            ) {
                let needed: Vec<&str> = needed.iter().map(String::as_str).collect();
                let binary = elf(Some(&path), &needed, None);
                let found = messages(&binary);
                prop_assert_eq!(found.len(), 1);
                prop_assert!(found[0].contains(&path));
            }

            #[test]
            fn a_store_path_anywhere_in_an_elf_is_always_refused(
                path in store_path(),
                loader in system_loader(),
                place in 0_u8..3,
            ) {
                let binary = match place {
                    0 => elf(Some(loader), &[&path], None),
                    1 => elf(Some(loader), &["libc.so.6"], Some(&path)),
                    _ => elf(Some(loader), &["libc.so.6"], Some(&format!("$ORIGIN:{path}"))),
                };
                let found = messages(&binary);
                prop_assert!(!found.is_empty(), "{path} was accepted");
                prop_assert!(found.iter().any(|m| m.contains(&path)));
            }

            #[test]
            fn a_macho_linking_only_system_libraries_is_portable(
                dylibs in proptest::collection::vec(system_dylib(), 0..6),
            ) {
                let dylibs: Vec<&str> = dylibs.iter().map(String::as_str).collect();
                prop_assert_eq!(messages(&macho(&dylibs, &[])), Vec::<String>::new());
            }

            #[test]
            fn a_store_path_anywhere_in_a_macho_is_always_refused(
                path in store_path(),
                system in proptest::collection::vec(system_dylib(), 0..3),
                as_rpath in any::<bool>(),
            ) {
                let mut dylibs: Vec<&str> = system.iter().map(String::as_str).collect();
                let rpaths: Vec<&str> = if as_rpath { vec![&path] } else { Vec::new() };
                if !as_rpath {
                    dylibs.push(&path);
                }
                let found = messages(&macho(&dylibs, &rpaths));
                prop_assert!(found.iter().any(|m| m.contains(&path)), "{path} was accepted");
            }

            /// The verifier reads whatever it is handed: it may refuse, never panic.
            #[test]
            fn arbitrary_bytes_never_panic(bytes in proptest::collection::vec(any::<u8>(), 0..2048)) {
                let _ = portability_violations(&bytes);
            }

            /// Damaged real headers are the likely way a malformed binary reaches it.
            #[test]
            fn damaged_executables_never_panic(
                macho_not_elf in any::<bool>(),
                flips in proptest::collection::vec((any::<usize>(), any::<u8>()), 0..8),
                keep in 0_usize..400,
            ) {
                let mut bytes = if macho_not_elf {
                    macho(&["/usr/lib/libSystem.B.dylib"], &["@loader_path"])
                } else {
                    elf(Some("/lib64/ld-linux-x86-64.so.2"), &["libc.so.6"], Some("$ORIGIN"))
                };
                for (at, value) in flips {
                    let len = bytes.len();
                    bytes[at % len] = value;
                }
                bytes.truncate(keep.max(1).min(bytes.len()));
                let _ = portability_violations(&bytes);
            }
        }
    }
}
