//! Windows-only checks for the W3 native worker isolation: a confined
//! command sees only its own workspace, every launch gets a unique identity
//! that nothing later or concurrent inherits, grants are revoked exactly on
//! exit, the network follows `sandbox.network`, the controller state stays
//! out, and closing the job ends the tree. These run on the ci.yml
//! windows-latest job; they only compile elsewhere (`cargo check --tests
//! --target x86_64-pc-windows-gnu`).
#![cfg(windows)]

use harness::windows_exec_seam::run_confined;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use windows_sys::Win32::{
    Foundation::CloseHandle,
    Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT},
    Security::{ACL, DACL_SECURITY_INFORMATION},
};

fn temp_root(name: &str) -> PathBuf {
    let root = std::env::temp_dir().join(format!(
        "entropy-windows-isolation-{name}-{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&root).expect("create the temp root");
    root
}

fn wide(path: &Path) -> String {
    path.to_string_lossy().replace('\'', "''")
}

/// Run one PowerShell script through the confined path and return its exit
/// code. `Mode::Required` must confine, never fall back: a refusal or an
/// unconfined run fails the test.
fn confined_script(root: &Path, script: &str, network: harness::sandbox::Network) -> i32 {
    let (output, unconfined) = run_confined(root, "sh", &["-c", script], network, false, None)
        .expect("the confined path runs under Mode::Required");
    assert!(
        unconfined.is_none(),
        "the run must be confined, not unconfined"
    );
    output.status.code().expect("the script exited with a code")
}

/// The ACE signature of a path's DACL: (type, flags, mask, SID bytes) per
/// entry, in order. Byte comparison of raw DACLs is representation-dependent;
/// the signature compares what the ACL actually authorises.
fn dacl_signature(path: &Path) -> Vec<(u8, u8, u32, Vec<u8>)> {
    let name: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(status, 0, "read the DACL of {}", path.display());
    let acl = unsafe { &*dacl };
    let bytes = unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), acl.AclSize as usize) };
    let mut signature = Vec::new();
    let mut offset = 8usize;
    while offset + 8 <= bytes.len() {
        let ace_size = u16::from_le_bytes([bytes[offset + 2], bytes[offset + 3]]) as usize;
        if ace_size < 8 || offset + ace_size > bytes.len() {
            break;
        }
        let ace = &bytes[offset..offset + ace_size];
        let sid_len = {
            let subauthorities = ace[9] as usize;
            8 + subauthorities * 4
        };
        signature.push((
            ace[0],
            ace[1],
            u32::from_le_bytes([ace[4], ace[5], ace[6], ace[7]]),
            ace[8..8 + sid_len].to_vec(),
        ));
        offset += ace_size;
    }
    signature
}

#[test]
fn a_confined_command_sees_only_the_workspace() {
    let workspace = temp_root("scope");
    let outside = temp_root("outside");
    let secret = outside.join("secret.txt");
    std::fs::write(&secret, "controller state").unwrap();
    let inside = workspace.join("inside.txt");
    std::fs::write(&inside, "workspace file").unwrap();
    // Read outside the workspace: the container has no ACE for it, so the
    // read must fail. Read inside and write a new file: both must work.
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Get-Content -LiteralPath '{}' | Out-Null; exit 1 }} catch {{}}; \
         Set-Content -LiteralPath '{}' -Value 'worker write' -NoNewline; \
         if ((Get-Content -LiteralPath '{}' -Raw) -ne 'worker write') {{ exit 2 }}; \
         exit 0",
        wide(&secret),
        wide(&workspace.join("new.txt")),
        wide(&workspace.join("new.txt")),
    );
    assert_eq!(
        confined_script(&workspace, &script, harness::sandbox::Network::None),
        0
    );
    assert!(workspace.join("new.txt").is_file());
}

#[test]
fn sequential_runs_inherit_nothing_from_earlier_runs() {
    // The first run writes a file into its workspace. The second run works
    // in a different workspace: every launch gets a unique identity, so the
    // earlier grants name a dead SID and the second run must not see the
    // first workspace at all.
    let first = temp_root("seq-first");
    let second = temp_root("seq-second");
    std::fs::write(first.join("earlier.txt"), "from the first run").unwrap();
    let first_script = format!(
        "Set-Content -LiteralPath '{}' -Value 'written by the first run'; exit 0",
        wide(&first.join("created.txt"))
    );
    assert_eq!(
        confined_script(&first, &first_script, harness::sandbox::Network::None),
        0
    );
    assert!(first.join("created.txt").is_file());
    let second_script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Get-Content -LiteralPath '{}' | Out-Null; exit 1 }} catch {{ exit 0 }}",
        wide(&first.join("created.txt"))
    );
    assert_eq!(
        confined_script(&second, &second_script, harness::sandbox::Network::None),
        0
    );
}

#[test]
fn simultaneous_runs_do_not_share_access() {
    // Two runs in disjoint workspaces overlap in time. Each may read its own
    // workspace and must be denied the other's: a shared identity would let
    // one run see (and write) through the other's grants.
    let a = temp_root("par-a");
    let b = temp_root("par-b");
    std::fs::write(a.join("a.txt"), "a").unwrap();
    std::fs::write(b.join("b.txt"), "b").unwrap();
    let read_other = |own: &PathBuf, other: &PathBuf| {
        format!(
            "Start-Sleep -Seconds 2; \
         $ErrorActionPreference = 'Stop'; \
         Get-Content -LiteralPath '{}' | Out-Null; \
         try {{ Get-Content -LiteralPath '{}' | Out-Null; exit 1 }} catch {{ exit 0 }}",
            wide(&own.join(if own == &a { "a.txt" } else { "b.txt" })),
            wide(&other.join(if other == &a { "a.txt" } else { "b.txt" })),
        )
    };
    let script_a = read_other(&a, &b);
    let script_b = read_other(&b, &a);
    let script_a = script_a.clone();
    std::thread::scope(|scope| {
        let a_handle =
            scope.spawn(move || confined_script(&a, &script_a, harness::sandbox::Network::None));
        let b_handle =
            scope.spawn(move || confined_script(&b, &script_b, harness::sandbox::Network::None));
        assert_eq!(a_handle.join().expect("run a"), 0);
        assert_eq!(b_handle.join().expect("run b"), 0);
    });
}

#[test]
fn a_read_only_run_cannot_write_what_an_earlier_run_wrote() {
    // A writable run creates the file; a later read-only run in the same
    // workspace must not be able to modify it, even though the file exists
    // and the workspace is the run's own root.
    let workspace = temp_root("downgrade");
    let file = workspace.join("target.txt");
    std::fs::write(&file, "original").unwrap();
    let write_script = format!(
        "Set-Content -LiteralPath '{}' -Value 'modified' -NoNewline; exit 0",
        wide(&file)
    );
    assert_eq!(
        confined_script(&workspace, &write_script, harness::sandbox::Network::None),
        0
    );
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "modified");
    // The read-only run: writable_files = Some(&[]) makes the root read-only.
    let read_script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Set-Content -LiteralPath '{}' -Value 'x' -ErrorAction Stop; exit 1 }} \
         catch {{ exit 0 }}",
        wide(&file)
    );
    let (output, unconfined) = run_confined(
        &workspace,
        "sh",
        &["-c", &read_script],
        harness::sandbox::Network::None,
        true,
        None,
    )
    .expect("the read-only confined run");
    assert!(unconfined.is_none());
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "modified");
}

#[test]
fn cleanup_revokes_every_grant_and_leaves_unrelated_acls_alone() {
    // The workspace file carries a pre-existing ACE that must survive. After
    // the run, the DACL must match the pre-run signature exactly: no leftover
    // container ACEs, no touched unrelated entries.
    let workspace = temp_root("cleanup");
    let file = workspace.join("kept.txt");
    std::fs::write(&file, "content").unwrap();
    let before = dacl_signature(&workspace);
    let before_file = dacl_signature(&file);
    let script = format!(
        "Get-Content -LiteralPath '{}' | Out-Null; \
         Set-Content -LiteralPath '{}' -Value 'x'; exit 0",
        wide(&file),
        wide(&workspace.join("scratch.txt")),
    );
    assert_eq!(
        confined_script(&workspace, &script, harness::sandbox::Network::None),
        0
    );
    let after = dacl_signature(&workspace);
    let after_file = dacl_signature(&file);
    assert_eq!(
        before, after,
        "the workspace root DACL kept run grants after cleanup"
    );
    assert_eq!(
        before_file, after_file,
        "the file DACL kept run grants after cleanup"
    );
}

#[test]
fn the_controller_state_stays_out_of_the_container() {
    let workspace = temp_root("state-workspace");
    let state = temp_root("state");
    let secret = state.join("secret.key");
    std::fs::write(&secret, "not for the worker").unwrap();
    // The private home the worker sees must not contain the controller's
    // profile data either.
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Get-Content -LiteralPath '{}' | Out-Null; exit 1 }} catch {{}}; \
         if ($env:USERPROFILE -eq '{}' -or $env:USERPROFILE -ne $env:HOME) {{ exit 2 }}; \
         if (!(Test-Path -LiteralPath $env:USERPROFILE -PathType Container)) {{ exit 3 }}; \
         exit 0",
        wide(&secret),
        wide(&PathBuf::from(std::env::var_os("USERPROFILE").unwrap())),
    );
    let (output, unconfined) = run_confined(
        &workspace,
        "sh",
        &["-c", &script],
        harness::sandbox::Network::None,
        false,
        Some(&state),
    )
    .expect("the confined path runs with a state directory");
    assert!(unconfined.is_none());
    assert_eq!(output.status.code(), Some(0));
}

#[test]
fn the_network_follows_the_policy() {
    let workspace = temp_root("network");
    // Windows isolates loopback separately from outbound Internet access.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let script = format!(
        "$c = [System.Net.Sockets.TcpClient]::new(); \
         try {{ $c.Connect('127.0.0.1', {port}); $c.Close(); exit 1 }} catch {{ exit 0 }}"
    );
    // Without the INTERNET_CLIENT capability the container has no network,
    // not even loopback.
    assert_eq!(
        confined_script(&workspace, &script, harness::sandbox::Network::None),
        0
    );
    // Use the same reachable Internet endpoint for the negative and positive
    // controls. Do not add a machine-wide AppContainer loopback exemption.
    let Some(endpoint) = std::env::var_os("ENTROPY_TEST_INTERNET_ENDPOINT") else {
        eprintln!("AppContainer Internet access: not_run (no test endpoint)");
        return;
    };
    use std::net::{TcpStream, ToSocketAddrs};
    let address = endpoint
        .to_str()
        .unwrap()
        .to_socket_addrs()
        .unwrap()
        .find(|a| a.is_ipv4() && !a.ip().is_loopback())
        .expect("an external IPv4 test endpoint");
    TcpStream::connect_timeout(&address, Duration::from_secs(10))
        .expect("the controller can reach the test endpoint");
    let script = format!(
        "$ErrorActionPreference = 'Stop'; $c = [System.Net.Sockets.TcpClient]::new(); \
         try {{ $c.Connect('{}', {}); $c.Close(); exit 10 }} catch {{ exit 11 }}",
        address.ip(),
        address.port()
    );
    assert_eq!(
        confined_script(&workspace, &script, harness::sandbox::Network::None),
        11
    );
    assert_eq!(
        confined_script(&workspace, &script, harness::sandbox::Network::Host),
        10
    );
}

#[test]
fn a_read_only_plan_writes_nothing_in_the_workspace() {
    let workspace = temp_root("read-only");
    let script = "$f = 'attempt.txt'; \
         try { Set-Content -LiteralPath $f -Value 'x' -ErrorAction Stop; exit 1 } \
         catch { exit 0 }";
    // writable_files = Some(&[]) makes the root read-only.
    let (output, unconfined) = run_confined(
        &workspace,
        "sh",
        &["-c", script],
        harness::sandbox::Network::None,
        true,
        None,
    )
    .expect("the confined path runs read-only");
    assert!(unconfined.is_none());
    assert_eq!(output.status.code(), Some(0));
    assert!(!workspace.join("attempt.txt").exists());
}

#[test]
fn closing_the_job_ends_the_confined_tree() {
    let workspace = temp_root("job");
    let pidfile = workspace.join("child.pid");
    // The worker spawns a sleeper descendant and records its PID. The
    // descendant is started in a hidden window so it does not hold the
    // worker's output pipes; the job close must end it anyway.
    let script = format!(
        "$p = Start-Process -FilePath 'powershell.exe' -ArgumentList '-NoProfile','-Command','Start-Sleep -Seconds 120' -PassThru -WindowStyle Hidden; \
         $p.Id | Out-File -FilePath '{}' -NoNewline -Encoding ascii",
        wide(&pidfile)
    );
    let (output, unconfined) = run_confined(
        &workspace,
        "sh",
        &["-c", &script],
        harness::sandbox::Network::None,
        false,
        None,
    )
    .expect("the confined run completes");
    assert!(unconfined.is_none());
    assert_eq!(output.status.code(), Some(0));
    // run_confined returned: the poll loop closed the job, which ends every
    // process still inside it. The sleeper must be gone.
    let pid: u32 = std::fs::read_to_string(&pidfile)
        .expect("the child PID file")
        .trim()
        .parse()
        .expect("a PID");
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let handle = unsafe {
            windows_sys::Win32::System::Threading::OpenProcess(
                windows_sys::Win32::System::Threading::PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        let mut code = 0u32;
        let alive = if handle.is_null() {
            false
        } else {
            let ok = unsafe {
                windows_sys::Win32::System::Threading::GetExitCodeProcess(handle, &mut code)
            };
            unsafe {
                CloseHandle(handle);
            }
            ok != 0 && code == windows_sys::Win32::Foundation::STILL_ACTIVE as u32
        };
        if !alive {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "sleeper {pid} survived the job close"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The inheritance state and the raw bytes of a path's DACL.
fn dacl_bytes(path: &Path) -> (u16, Vec<u8>) {
    let name: Vec<u16> = path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut dacl: *mut ACL = std::ptr::null_mut();
    let mut descriptor: *mut std::ffi::c_void = std::ptr::null_mut();
    let status = unsafe {
        GetNamedSecurityInfoW(
            name.as_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut descriptor,
        )
    };
    assert_eq!(status, 0, "read the DACL of {}", path.display());
    let (mut control, mut revision) = (0u16, 0u32);
    let ok = unsafe {
        windows_sys::Win32::Security::GetSecurityDescriptorControl(
            descriptor,
            &mut control,
            &mut revision,
        )
    };
    assert_ne!(ok, 0, "read the control bits of {}", path.display());
    let size = unsafe { (*dacl).AclSize } as usize;
    let bytes = unsafe { std::slice::from_raw_parts(dacl.cast::<u8>(), size) }.to_vec();
    unsafe {
        windows_sys::Win32::Foundation::LocalFree(descriptor);
    }
    (control, bytes)
}

fn dacls(paths: &[PathBuf]) -> Vec<(u16, Vec<u8>)> {
    paths.iter().map(|path| dacl_bytes(path)).collect()
}

/// A directory with the shape of a plain clone.
fn plain_clone(name: &str) -> PathBuf {
    let root = temp_root(name);
    std::fs::create_dir_all(root.join(".git/hooks")).unwrap();
    std::fs::write(root.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::write(root.join(".git/config"), "[core]\n").unwrap();
    std::fs::write(root.join("normal.txt"), "original").unwrap();
    root
}

#[test]
fn a_writable_run_cannot_change_git_metadata() {
    let root = plain_clone("git");
    let git = root.join(".git");
    let link = root.join("link");
    let junction = std::process::Command::new("cmd.exe")
        .args(["/c", "mklink", "/J"])
        .arg(&link)
        .arg(&git)
        .status()
        .unwrap();
    assert!(junction.success());
    let kept = [
        root.clone(),
        git.clone(),
        git.join("config"),
        root.join("normal.txt"),
    ];
    let before = dacls(&kept);
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Set-Content -LiteralPath '{hook}' -Value 'x'; exit 1 }} catch {{}}; \
         try {{ Add-Content -LiteralPath '{config}' -Value 'x'; exit 2 }} catch {{}}; \
         try {{ Add-Content -LiteralPath '{linked}' -Value 'x'; exit 3 }} catch {{}}; \
         try {{ Remove-Item -LiteralPath '{git}' -Recurse -Force; exit 4 }} catch {{}}; \
         try {{ Rename-Item -LiteralPath '{git}' -NewName 'moved'; exit 5 }} catch {{}}; \
         if ((Get-Content -LiteralPath '{head}' -Raw) -notlike 'ref:*') {{ exit 6 }}; \
         Set-Content -LiteralPath '{normal}' -Value 'changed' -NoNewline; \
         Set-Content -LiteralPath '{new}' -Value 'new' -NoNewline; \
         if ((Get-Content -LiteralPath '{new}' -Raw) -ne 'new') {{ exit 7 }}; \
         exit 0",
        hook = wide(&git.join("hooks").join("x")),
        config = wide(&git.join("config")),
        linked = wide(&link.join("config")),
        git = wide(&git),
        head = wide(&git.join("HEAD")),
        normal = wide(&root.join("normal.txt")),
        new = wide(&root.join("new.txt")),
    );
    assert_eq!(
        confined_script(&root, &script, harness::sandbox::Network::None),
        0
    );
    assert!(!git.join("hooks").join("x").exists());
    assert_eq!(
        std::fs::read_to_string(git.join("config")).unwrap(),
        "[core]\n"
    );
    assert!(git.join("HEAD").is_file());
    assert!(!root.join("moved").exists());
    assert_eq!(
        std::fs::read_to_string(root.join("normal.txt")).unwrap(),
        "changed"
    );
    assert_eq!(before, dacls(&kept), "cleanup did not restore the DACLs");
    // The file the worker created keeps no AppContainer entry: authority 15
    // with the eight subauthorities of a container SID.
    assert!(!dacl_signature(&root.join("new.txt"))
        .iter()
        .any(|(_, _, _, sid)| sid[1] >= 8 && sid[7] == 15));
    std::fs::remove_dir(&link).unwrap();
}

#[test]
fn a_writable_run_cannot_change_a_linked_worktree_git_file() {
    let root = temp_root("git-file");
    let git = root.join(".git");
    std::fs::write(&git, "gitdir: C:/nowhere\n").unwrap();
    let kept = [root.clone(), git.clone()];
    let before = dacls(&kept);
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Set-Content -LiteralPath '{git}' -Value 'x'; exit 1 }} catch {{}}; \
         try {{ Remove-Item -LiteralPath '{git}' -Force; exit 2 }} catch {{}}; \
         if ((Get-Content -LiteralPath '{git}' -Raw) -notlike 'gitdir:*') {{ exit 3 }}; \
         Set-Content -LiteralPath '{new}' -Value 'new'; exit 0",
        git = wide(&git),
        new = wide(&root.join("new.txt")),
    );
    assert_eq!(
        confined_script(&root, &script, harness::sandbox::Network::None),
        0
    );
    assert_eq!(
        std::fs::read_to_string(&git).unwrap(),
        "gitdir: C:/nowhere\n"
    );
    assert_eq!(before, dacls(&kept), "cleanup did not restore the DACLs");
}

#[test]
fn a_writable_run_cannot_create_git_metadata() {
    let root = temp_root("git-new");
    let git = root.join(".git");
    let before = dacls(std::slice::from_ref(&root));
    let script = format!(
        "$ErrorActionPreference = 'Stop'; \
         try {{ Set-Content -LiteralPath '{config}' -Value 'x'; exit 1 }} catch {{}}; \
         try {{ New-Item -ItemType Directory -Path '{hooks}' | Out-Null; exit 2 }} catch {{}}; \
         exit 0",
        config = wide(&git.join("config")),
        hooks = wide(&git.join("hooks")),
    );
    assert_eq!(
        confined_script(&root, &script, harness::sandbox::Network::None),
        0
    );
    assert!(!git.exists(), "the empty placeholder stays after the run");
    assert_eq!(before, dacls(std::slice::from_ref(&root)));
}

#[test]
fn the_end_of_a_concurrent_run_does_not_open_git_metadata() {
    let root = plain_clone("git-concurrent");
    let config = root.join(".git").join("config");
    let kept = [root.clone(), root.join(".git"), config.clone()];
    let before = dacls(&kept);
    let slow = format!(
        "Start-Sleep -Seconds 8; $ErrorActionPreference = 'Stop'; \
         try {{ Add-Content -LiteralPath '{}' -Value 'x'; exit 1 }} catch {{ exit 0 }}",
        wide(&config)
    );
    std::thread::scope(|scope| {
        let slow = scope.spawn(|| confined_script(&root, &slow, harness::sandbox::Network::None));
        assert_eq!(
            confined_script(&root, "exit 0", harness::sandbox::Network::None),
            0
        );
        assert_eq!(slow.join().expect("the slow run"), 0);
    });
    assert_eq!(std::fs::read_to_string(&config).unwrap(), "[core]\n");
    assert_eq!(before, dacls(&kept), "cleanup did not restore the DACLs");
}

#[test]
fn an_output_flood_is_bounded() {
    let root = temp_root("flood");
    let script = "$s = 'x' * 1048575; \
         1..12 | ForEach-Object { [Console]::Out.Write($s + \"`n\"); \
         [Console]::Error.Write($s + \"`n\") }; exit 0";
    let (output, unconfined) = run_confined(
        &root,
        "sh",
        &["-c", script],
        harness::sandbox::Network::None,
        false,
        None,
    )
    .expect("the confined flood run");
    assert!(unconfined.is_none());
    assert_eq!(output.status.code(), Some(0));
    let marker: &[u8] = b"\n\xff[output truncated: ";
    for stream in [&output.stdout, &output.stderr] {
        assert!(stream.len() < 8 * 1024 * 1024 + 100);
        assert!(stream.windows(marker.len()).any(|part| part == marker));
    }
}

#[test]
fn a_build_directory_that_is_a_link_gets_no_write_access() {
    let root = plain_clone("target-link");
    let outside = temp_root("target-outside");
    std::fs::write(outside.join("kept.txt"), "kept").unwrap();
    let junction = std::process::Command::new("cmd.exe")
        .args(["/c", "mklink", "/J"])
        .arg(root.join("target"))
        .arg(&outside)
        .status()
        .unwrap();
    assert!(junction.success());
    let kept = [outside.clone(), outside.join("kept.txt")];
    let before = dacls(&kept);
    let result = run_confined(
        &root,
        "sh",
        &["-c", "exit 0"],
        harness::sandbox::Network::None,
        false,
        None,
    );
    assert!(result.is_err(), "the run must be refused");
    assert_eq!(before, dacls(&kept));
    std::fs::remove_dir(root.join("target")).unwrap();
}
