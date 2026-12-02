use crate::host_event::HostEvent;
use core_foundation_sys::base::{CFEqual, CFRelease};
use core_foundation_sys::number::kCFBooleanTrue;
use core_foundation_sys::string::{CFStringCreateWithCString, kCFStringEncodingUTF8};
use std::cell::RefCell;
use std::io;
use std::os::fd::IntoRawFd;
use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};
use std::os::unix::net::UnixDatagram;
use std::path::Path;
use std::ptr;
use std::rc::Rc;
use std::time::{Duration, Instant};

use block2::RcBlock;
use objc2::AnyThread;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::AnyObject;
use objc2_foundation::{NSArray, NSDate, NSError, NSFileHandle, NSRunLoop, NSString, NSURL};
use objc2_virtualization::*;

use crate::args::Args;
use crate::endpoint::Endpoint;
use crate::workspace_share::WorkspaceShare;

use crate::{lease, snapshot};

fn file_url(path: &Path) -> io::Result<Retained<NSURL>> {
    NSURL::from_file_path(path)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "invalid guest artifact path"))
}

fn disk_device(path: &Path, read_only: bool) -> io::Result<Retained<VZStorageDeviceConfiguration>> {
    let url = file_url(path)?;
    // The validated file URL and attachment stay live across their Objective-C calls.
    unsafe {
        let disk = VZDiskImageStorageDeviceAttachment::initWithURL_readOnly_error(
            VZDiskImageStorageDeviceAttachment::alloc(),
            &url,
            read_only,
        )
        .map_err(|error| io::Error::other(error.to_string()))?;
        let device =
            VZVirtioBlockDeviceConfiguration::initWithAttachment(VZVirtioBlockDeviceConfiguration::alloc(), &disk);
        Ok(Retained::into_super(device))
    }
}

unsafe extern "C" {
    fn sandbox_configure_compute(config: *const VZVirtualMachineConfiguration) -> *mut AnyObject;
}

pub(crate) fn metal_available() -> bool {
    unsafe {
        let config = VZVirtualMachineConfiguration::new();
        Retained::from_raw(sandbox_configure_compute(&*config)).is_some()
    }
}

fn machine(
    args: &Args,
    disk: &Path,
    socket: UnixDatagram,
    device: &mut Option<Retained<AnyObject>>,
    workspace: Option<&WorkspaceShare<'_>>,
) -> io::Result<Retained<VZVirtualMachine>> {
    let kernel = file_url(&args.kernel)?;
    let ramdisk = file_url(&args.initrd)?;
    let mut disks = vec![disk_device(disk, false)?];
    if let Some(control_disk) = &args.control_disk {
        disks.push(disk_device(control_disk, true)?);
    }
    let file = NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), socket.into_raw_fd(), true);
    // This process uses VZ's default main queue; creation, state changes, and callbacks run there.
    unsafe {
        let config = VZVirtualMachineConfiguration::new();
        if args.metal {
            *device =
                Some(Retained::from_raw(sandbox_configure_compute(&*config)).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::Unsupported, "virtual Metal device is unavailable")
                })?);
        }
        let loader = VZLinuxBootLoader::initWithKernelURL(VZLinuxBootLoader::alloc(), &kernel);
        loader.setInitialRamdiskURL(Some(&ramdisk));
        loader.setCommandLine(&NSString::from_str(&args.boot_args));
        config.setBootLoader(Some(&loader));
        config.setCPUCount(args.cpus.get());
        config.setMemorySize(u64::from(args.memory_mib.get()) * 1024 * 1024);
        config.setStorageDevices(&NSArray::from_retained_slice(&disks));
        let attachment = VZFileHandleNetworkDeviceAttachment::initWithFileHandle(
            VZFileHandleNetworkDeviceAttachment::alloc(),
            &file,
        );
        let nic = VZVirtioNetworkDeviceConfiguration::new();
        nic.setAttachment(Some(&attachment));
        config.setNetworkDevices(&NSArray::from_retained_slice(&[Retained::into_super(nic)]));
        let entropy = VZVirtioEntropyDeviceConfiguration::new();
        config.setEntropyDevices(&NSArray::from_retained_slice(&[Retained::into_super(entropy)]));
        if let Some(workspace) = workspace {
            workspace.verify_path()?;
            let url = file_url(workspace.path())?;
            let dir = VZSharedDirectory::initWithURL_readOnly(VZSharedDirectory::alloc(), &url, !args.share_writable);
            let share = VZSingleDirectoryShare::initWithDirectory(VZSingleDirectoryShare::alloc(), &dir);
            let fs = VZVirtioFileSystemDeviceConfiguration::initWithTag(
                VZVirtioFileSystemDeviceConfiguration::alloc(),
                &NSString::from_str("workspace"),
            );
            fs.setShare(Some(&share));
            config.setDirectorySharingDevices(&NSArray::from_retained_slice(&[Retained::into_super(fs)]));
        }
        if let Some(path) = &args.serial_log {
            let log = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(path)?;
            let file =
                NSFileHandle::initWithFileDescriptor_closeOnDealloc(NSFileHandle::alloc(), log.into_raw_fd(), true);
            let attachment = VZFileHandleSerialPortAttachment::initWithFileHandleForReading_fileHandleForWriting(
                VZFileHandleSerialPortAttachment::alloc(),
                None,
                Some(&file),
            );
            let port = VZVirtioConsoleDeviceSerialPortConfiguration::new();
            port.setAttachment(Some(&attachment));
            config.setSerialPorts(&NSArray::from_retained_slice(&[Retained::into_super(port)]));
        }
        config
            .validateWithError()
            .map_err(|error| io::Error::other(error.to_string()))?;
        Ok(VZVirtualMachine::initWithConfiguration(
            VZVirtualMachine::alloc(),
            &config,
        ))
    }
}

fn pulse() {
    autoreleasepool(|_| {
        NSRunLoop::currentRunLoop().runUntilDate(&NSDate::dateWithTimeIntervalSinceNow(0.005));
    });
}

#[derive(Clone, Copy)]
enum Transition {
    Start,
    Stop,
    Pause,
    Resume,
}

fn transition(vm: &VZVirtualMachine, action: Transition) -> io::Result<()> {
    let result = Rc::new(RefCell::new(None));
    let output = Rc::clone(&result);
    let completion = RcBlock::new(move |error: *mut NSError| {
        // VZ supplies nil on success or a borrowed NSError for the duration of this callback.
        let status = unsafe { error.as_ref() }.map_or(Ok(()), |err| Err(io::Error::other(err.to_string())));
        output.replace(Some(status));
    });
    let timeout = if matches!(action, Transition::Start) {
        Duration::from_secs(30)
    } else {
        Duration::from_secs(10)
    };
    unsafe {
        match action {
            Transition::Start => vm.startWithCompletionHandler(&completion),
            Transition::Stop => vm.stopWithCompletionHandler(&completion),
            Transition::Pause => vm.pauseWithCompletionHandler(&completion),
            Transition::Resume => vm.resumeWithCompletionHandler(&completion),
        }
    }
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if let Some(status) = result.borrow_mut().take() {
            return status;
        }
        if matches!(action, Transition::Start) && lease::stopping() {
            return Err(io::Error::new(
                io::ErrorKind::Interrupted,
                "lease owner disconnected during boot",
            ));
        }
        pulse();
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        "virtual machine transition timed out",
    ))
}

pub(crate) fn run(args: Args) -> io::Result<()> {
    let owner = lease::watch_owner(&args.state_dir)?;
    let mut snapshots = args.snapshot_dir.as_deref().map(snapshot::Store::new).transpose()?;
    if !unsafe { VZVirtualMachine::isSupported() } {
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "Virtualization.framework is unavailable",
        ));
    }
    let workspace = match (args.share_dir.as_deref(), args.share_device.zip(args.share_inode)) {
        (Some(path), Some(expected)) => Some(WorkspaceShare::open(path, expected)?),
        (None, None) => None,
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "workspace requires a path and identity",
            ));
        }
    };
    let lease = lease::private_directory(&args.state_dir)?;
    let disk = lease.path().join("root.img");
    crate::disk::copy_private(&args.disk, &disk)?;
    std::fs::set_permissions(&disk, std::fs::Permissions::from_mode(0o600))?;
    if lease::stopping() {
        return Ok(());
    }
    let (host, guest) = lease::network_pair()?;
    let mut endpoint = Endpoint::new(
        host,
        args.host_ipv4,
        args.guest_ipv4,
        args.guest_agent_port,
        args.model_relay_guest_port.zip(args.model_relay_host_port),
    )?;
    for (path, port) in [
        (args.git_fetch_relay_socket.as_ref(), args.git_fetch_relay_port),
        (args.git_push_relay_socket.as_ref(), args.git_push_relay_port),
    ] {
        if let Some((path, port)) = path.zip(port) {
            endpoint.attach_unix_relay(args.host_ipv4, port, path.clone())?;
        }
    }
    let mut compute_device = None;
    let vm = machine(&args, &disk, guest, &mut compute_device, workspace.as_ref())?;
    // Virtualization.framework takes a URL, so the operator must keep the share's parent stable.
    if let Some(workspace) = &workspace {
        workspace.verify_path()?;
    }
    transition(&vm, Transition::Start)?;
    if let Some(workspace) = &workspace
        && let Err(error) = workspace.verify_path()
    {
        if unsafe { vm.canStop() } {
            transition(&vm, Transition::Stop)?;
        }
        return Err(error);
    }
    crate::emit(HostEvent::Running {
        control_port: endpoint.port()?,
    })?;
    let result = loop {
        if lease::stopping() {
            break Ok(());
        }
        if unsafe { vm.state() } != VZVirtualMachineState::Running {
            break Err(io::Error::other("guest exited unexpectedly"));
        }
        if let Err(error) = endpoint.poll() {
            break Err(error);
        }
        if let Ok(request) = owner.commands.try_recv()
            && let Err(error) = capture(&vm, &disk, &endpoint, snapshots.as_mut(), workspace.is_some(), &request)
        {
            break Err(error);
        }
        pulse();
    };
    if unsafe { vm.canStop() } {
        transition(&vm, Transition::Stop)?;
    }
    result?;
    crate::emit(HostEvent::Stopped)
}

fn capture(
    vm: &VZVirtualMachine,
    disk: &Path,
    endpoint: &Endpoint,
    store: Option<&mut snapshot::Store>,
    shared: bool,
    request: &snapshot::Request,
) -> io::Result<()> {
    let snapshot::Request::Snapshot { id, guest_synced } = request;
    let Some(store) = store else {
        return request.refuse("disabled");
    };
    if shared {
        return request.refuse("live_mount");
    }
    if store.already_saved(id) {
        return snapshot::saved(id);
    }
    if !guest_synced || endpoint.has_open_streams() {
        return request.refuse("guest_busy");
    }
    transition(vm, Transition::Pause)?;
    let result = store.capture(id, disk);
    transition(vm, Transition::Resume)?;
    match result {
        Ok(()) => snapshot::saved(id),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => request.refuse("id_conflict"),
        Err(_) => request.refuse("storage_error"),
    }
}

// The Security framework queries the current process's signed entitlements.
#[link(name = "Security", kind = "framework")]
unsafe extern "C" {
    fn SecTaskCreateFromSelf(
        allocator: core_foundation_sys::base::CFAllocatorRef,
    ) -> core_foundation_sys::base::CFTypeRef;
    fn SecTaskCopyValueForEntitlement(
        task: core_foundation_sys::base::CFTypeRef,
        key: core_foundation_sys::string::CFStringRef,
        error: *mut core_foundation_sys::error::CFErrorRef,
    ) -> core_foundation_sys::base::CFTypeRef;
}

pub(crate) fn available() -> bool {
    // Every non-null Create/Copy result is released once. The constant CFBoolean is borrowed.
    unsafe {
        if !VZVirtualMachine::isSupported() {
            return false;
        }
        let task = SecTaskCreateFromSelf(ptr::null());
        if task.is_null() {
            return false;
        }
        let key = CFStringCreateWithCString(
            ptr::null(),
            c"com.apple.security.virtualization".as_ptr(),
            kCFStringEncodingUTF8,
        );
        if key.is_null() {
            CFRelease(task);
            return false;
        }
        let val = SecTaskCopyValueForEntitlement(task, key, ptr::null_mut());
        let present = !val.is_null() && CFEqual(val, kCFBooleanTrue.cast()) != 0;
        if !val.is_null() {
            CFRelease(val);
        }
        CFRelease(key.cast());
        CFRelease(task);
        present
    }
}
