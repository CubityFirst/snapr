//! Keeps NVIDIA's in-game overlay out of snapr. The overlay (NVIDIA App's)
//! hooks into programs it takes for games and draws its stats, prompts and
//! notifications into their frames, which in the capture view can turn the
//! frozen screen bright and see-through. NVIDIA's own driver profiles keep
//! it out of desktop apps (Chrome, Discord, OBS, Explorer, ...) with a
//! setting that snapr puts in a profile of its own, through NvAPI. Setting
//! it takes administrator rights, so snapr asks once, then runs itself
//! elevated to do it (`snapr --nvidia-profile`).

use std::ffi::c_void;
use std::os::windows::ffi::OsStrExt;
use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{CloseHandle, ERROR_CANCELLED, GetLastError, WAIT_OBJECT_0};
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject};
use windows_sys::Win32::UI::Shell::{
    SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
    ShellExecuteExW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_SETFOREGROUND, MB_TOPMOST, MB_YESNO,
    MESSAGEBOX_STYLE, MessageBoxW, SW_HIDE,
};

/// What snapr runs itself as, elevated, to keep the overlay out.
pub const ARG: &str = "--nvidia-profile";

/// The driver setting NVIDIA's profiles for desktop apps have (it isn't in
/// NVIDIA's headers), and its flag that keeps the overlay out.
const SETTING: u32 = 0x809D_5F60;
const KEEP_OUT: u32 = 0x1000_0000;
/// The profile snapr's file is put in when it's in none.
const PROFILE: &str = "snapr";

/// An NvAPI_Status; 0 is success.
type Status = i32;
const OK: Status = 0;
const LIBRARY_NOT_FOUND: Status = -2;
const SETTING_NOT_FOUND: Status = -160;
const PROFILE_NOT_FOUND: Status = -163;
const EXECUTABLE_NOT_FOUND: Status = -166;

/// An NvDRSSessionHandle or NvDRSProfileHandle.
type Handle = *mut c_void;
/// NvAPI_UnicodeString.
type Text = [u16; 2048];

/// NVDRS_PROFILE_V1.
#[allow(dead_code)] // nvapi.h's layout, most of it unused here
#[repr(C)]
struct Profile {
    version: u32,
    name: Text,
    gpu_support: u32,
    is_predefined: u32,
    apps: u32,
    settings: u32,
}

/// NVDRS_APPLICATION_V4.
#[allow(dead_code)]
#[repr(C)]
struct Application {
    version: u32,
    is_predefined: u32,
    name: Text,
    friendly_name: Text,
    launcher: Text,
    file_in_folder: Text,
    flags: u32,
    command_line: Text,
}

/// NVDRS_SETTING_V1. Its values are unions of a number, a string and a
/// binary blob, the biggest (4100 bytes); only numbers are used here.
#[allow(dead_code)]
#[repr(C)]
struct Setting {
    version: u32,
    name: Text,
    id: u32,
    kind: u32,
    location: u32,
    is_current_predefined: u32,
    is_predefined_valid: u32,
    predefined: [u32; 1025],
    current: [u32; 1025],
}

const _: () = assert!(
    size_of::<Profile>() == 4116
        && size_of::<Application>() == 20492
        && size_of::<Setting>() == 12320
);

/// NvAPI's `MAKE_NVAPI_VERSION`.
const fn version<T>(v: u32) -> u32 {
    size_of::<T>() as u32 | v << 16
}

impl Profile {
    fn new() -> Box<Self> {
        // SAFETY: integers only, which zero is valid for.
        let mut s: Box<Self> = unsafe { Box::new_zeroed().assume_init() };
        s.version = version::<Self>(1);
        s
    }
}

impl Application {
    fn new() -> Box<Self> {
        // SAFETY: as for `Profile`.
        let mut s: Box<Self> = unsafe { Box::new_zeroed().assume_init() };
        s.version = version::<Self>(4);
        s
    }
}

impl Setting {
    fn new() -> Box<Self> {
        // SAFETY: as for `Profile`.
        let mut s: Box<Self> = unsafe { Box::new_zeroed().assume_init() };
        s.version = version::<Self>(1);
        s
    }
}

/// NvAPI's driver settings (DRS) functions, from the driver's nvapi64.dll,
/// which stays loaded.
struct Drs {
    create_session: unsafe extern "C" fn(*mut Handle) -> Status,
    destroy_session: unsafe extern "C" fn(Handle) -> Status,
    load_settings: unsafe extern "C" fn(Handle) -> Status,
    save_settings: unsafe extern "C" fn(Handle) -> Status,
    find_application:
        unsafe extern "C" fn(Handle, *const u16, *mut Handle, *mut Application) -> Status,
    find_profile: unsafe extern "C" fn(Handle, *const u16, *mut Handle) -> Status,
    create_profile: unsafe extern "C" fn(Handle, *mut Profile, *mut Handle) -> Status,
    create_application: unsafe extern "C" fn(Handle, Handle, *mut Application) -> Status,
    delete_profile: unsafe extern "C" fn(Handle, Handle) -> Status,
    get_setting: unsafe extern "C" fn(Handle, Handle, u32, *mut Setting) -> Status,
    set_setting: unsafe extern "C" fn(Handle, Handle, *mut Setting) -> Status,
}

type QueryInterface = unsafe extern "C" fn(u32) -> *const c_void;

/// The NvAPI function with this id (nvapi_interface.h's), as `F`.
///
/// # Safety
/// `F` must be the function's signature in nvapi.h.
unsafe fn func<F: Copy>(query: QueryInterface, id: u32) -> Option<F> {
    const { assert!(size_of::<F>() == size_of::<*const c_void>()) };
    // SAFETY: it takes any id, and returns null for ones it hasn't got.
    let f = unsafe { query(id) };
    // SAFETY: `F` is a function pointer (the caller's promise), as big as `f`.
    (!f.is_null()).then(|| unsafe { std::mem::transmute_copy(&f) })
}

impl Drs {
    /// None without NVIDIA's driver, or when it won't start.
    fn load() -> Option<Self> {
        let name = wide("nvapi64.dll");
        // SAFETY: the name is NUL-terminated and outlives the call. Only
        // System32's: the elevated copy loads it too, and snapr's own folder
        // may be anyone's to write to.
        let lib =
            unsafe { LoadLibraryExW(name.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32) };
        if lib.is_null() {
            return None;
        }
        // SAFETY: the name is NUL-terminated.
        let query = unsafe { GetProcAddress(lib, c"nvapi_QueryInterface".as_ptr().cast()) }?;
        // SAFETY: it's `void *nvapi_QueryInterface(NvU32 id)`.
        let query = unsafe {
            std::mem::transmute::<unsafe extern "system" fn() -> isize, QueryInterface>(query)
        };
        // SAFETY: each id is that of the function nvapi.h gives the
        // signature of the variable or field it's put in.
        unsafe {
            let initialize: unsafe extern "C" fn() -> Status = func(query, 0x0150_E828)?;
            if initialize() != OK {
                return None;
            }
            Some(Drs {
                create_session: func(query, 0x0694_D52E)?,
                destroy_session: func(query, 0xDAD9_CFF8)?,
                load_settings: func(query, 0x375D_BD6B)?,
                save_settings: func(query, 0xFCBC_7E14)?,
                find_application: func(query, 0xEEE5_66B2)?,
                find_profile: func(query, 0x7E4A_9A0B)?,
                create_profile: func(query, 0xCC17_6068)?,
                create_application: func(query, 0x4347_A9DE)?,
                delete_profile: func(query, 0x1709_3206)?,
                get_setting: func(query, 0x73BF_8338)?,
                set_setting: func(query, 0x577D_D202)?,
            })
        }
    }
}

// SAFETY (for every NvAPI call below): the arguments are those nvapi.h asks
// for: the session's handle, profile handles it gave, NUL-terminated strings,
// and structs with their versions set, all outliving the call.

/// NVIDIA's driver settings, loaded to read and change.
struct Session<'a> {
    drs: &'a Drs,
    handle: Handle,
}

impl<'a> Session<'a> {
    fn open(drs: &'a Drs) -> Result<Self, Status> {
        let mut handle = null_mut();
        check(unsafe { (drs.create_session)(&mut handle) })?;
        let session = Session { drs, handle };
        check(unsafe { (drs.load_settings)(handle) })?;
        Ok(session)
    }

    /// The profile the program called `app` is in, if any.
    fn app_profile(&self, app: &str) -> Result<Option<Handle>, Status> {
        let (name, mut info, mut profile) = (text(app), Application::new(), null_mut());
        match unsafe {
            (self.drs.find_application)(self.handle, name.as_ptr(), &mut profile, &mut *info)
        } {
            OK => Ok(Some(profile)),
            EXECUTABLE_NOT_FOUND => Ok(None),
            status => Err(status),
        }
    }

    /// The profile called `name`, if there is one.
    fn profile(&self, name: &str) -> Result<Option<Handle>, Status> {
        let (name, mut profile) = (text(name), null_mut());
        match unsafe { (self.drs.find_profile)(self.handle, name.as_ptr(), &mut profile) } {
            OK => Ok(Some(profile)),
            PROFILE_NOT_FOUND => Ok(None),
            status => Err(status),
        }
    }

    /// The setting's value for `profile`, 0 if it has none.
    fn value(&self, profile: Handle) -> Result<u32, Status> {
        let mut setting = Setting::new();
        match unsafe { (self.drs.get_setting)(self.handle, profile, SETTING, &mut *setting) } {
            OK => Ok(setting.current[0]),
            SETTING_NOT_FOUND => Ok(0),
            status => Err(status),
        }
    }

    /// Whether the overlay's kept out of snapr, by each of its names.
    fn kept_out(&self) -> Result<bool, Status> {
        for name in names() {
            match self.app_profile(&name)? {
                Some(profile) if self.value(profile)? & KEEP_OUT != 0 => {}
                _ => return Ok(false),
            }
        }
        Ok(true)
    }

    /// Keeps the overlay out of snapr, by each of its names, and saves that.
    fn keep_out(&self) -> Result<(), Status> {
        for name in names() {
            let profile = match self.app_profile(&name)? {
                Some(profile) => profile,
                None => {
                    let ours = match self.profile(PROFILE)? {
                        Some(ours) => ours,
                        None => {
                            let (mut info, mut ours) = (Profile::new(), null_mut());
                            info.name = text(PROFILE);
                            // GeForce and Quadro, as in NVIDIA's own profiles.
                            info.gpu_support = 0b11;
                            check(unsafe {
                                (self.drs.create_profile)(self.handle, &mut *info, &mut ours)
                            })?;
                            ours
                        }
                    };
                    let mut app = Application::new();
                    app.name = text(&name);
                    app.friendly_name = text(PROFILE);
                    check(unsafe { (self.drs.create_application)(self.handle, ours, &mut *app) })?;
                    ours
                }
            };
            let value = self.value(profile)?;
            if value & KEEP_OUT == 0 {
                let mut setting = Setting::new();
                // A number (its `kind` 0).
                setting.id = SETTING;
                setting.current[0] = value | KEEP_OUT;
                check(unsafe { (self.drs.set_setting)(self.handle, profile, &mut *setting) })?;
            }
        }
        self.save()
    }

    fn save(&self) -> Result<(), Status> {
        check(unsafe { (self.drs.save_settings)(self.handle) })
    }
}

impl Drop for Session<'_> {
    fn drop(&mut self) {
        unsafe { (self.drs.destroy_session)(self.handle) };
    }
}

fn check(status: Status) -> Result<(), Status> {
    if status == OK { Ok(()) } else { Err(status) }
}

/// The names snapr's file goes by: snapr.exe, and its own if it's another
/// (a download's, until it's moved to the Programs folder).
fn names() -> Vec<String> {
    let mut names = vec!["snapr.exe".to_string()];
    let own = crate::update::exe()
        .ok()
        .and_then(|exe| exe.file_name()?.to_str());
    if let Some(own) = own.filter(|own| !own.eq_ignore_ascii_case("snapr.exe")) {
        names.push(own.to_string());
    }
    names
}

/// Asks whether to keep NVIDIA's overlay out of snapr, if its driver lets it
/// in, and does if so (Windows asks too). Call before the GPU's set up.
/// Returns whether that's settled: kept out, turned down, or failed (which
/// it says); not when there's no NVIDIA driver, or its settings couldn't be
/// read, to look again next time.
pub fn offer() -> bool {
    let Some(drs) = Drs::load() else {
        return false;
    };
    match Session::open(&drs).and_then(|session| session.kept_out()) {
        Ok(true) => return true,
        Ok(false) => {}
        Err(status) => {
            eprintln!("couldn't read NVIDIA's driver settings (NvAPI error {status})");
            return false;
        }
    }
    let question = "NVIDIA's in-game overlay counts snapr as a game and draws into its capture \
        view, which can turn the frozen screen bright and see-through.\n\nKeep NVIDIA's overlay \
        out of snapr? Windows will ask for permission, as it's a driver setting.";
    if message(
        question,
        MB_YESNO | MB_ICONQUESTION | MB_SETFOREGROUND | MB_TOPMOST,
    ) != IDYES
    {
        return true;
    }
    let error = match run_elevated() {
        Ok(None | Some(0)) => return true,
        Ok(Some(status)) => format!("NvAPI error {}", status as Status),
        Err(e) => e,
    };
    message(
        &format!("Couldn't keep NVIDIA's overlay out of snapr ({error})."),
        MB_OK | MB_ICONERROR,
    );
    true
}

/// `snapr --nvidia-profile`, which `offer` runs elevated: keeps the overlay
/// out. Returns the exit code, an NvAPI_Status.
pub fn add() -> i32 {
    match Drs::load() {
        Some(drs) => Session::open(&drs)
            .and_then(|session| session.keep_out())
            .err()
            .unwrap_or(OK),
        None => LIBRARY_NOT_FOUND,
    }
}

/// Deletes the profile snapr put itself in, for an uninstall. This needs no
/// administrator rights.
pub fn remove() {
    let Some(drs) = Drs::load() else {
        return;
    };
    let result = Session::open(&drs).and_then(|session| match session.profile(PROFILE)? {
        Some(ours) => {
            check(unsafe { (drs.delete_profile)(session.handle, ours) })?;
            session.save()
        }
        None => Ok(()),
    });
    if let Err(status) = result {
        eprintln!("couldn't delete snapr's NVIDIA profile (NvAPI error {status})");
    }
}

/// Runs `snapr --nvidia-profile` as administrator, which Windows asks the
/// user about, and waits for it. Its exit code, or None if they said no.
fn run_elevated() -> Result<Option<u32>, String> {
    let exe = crate::update::exe()?;
    let file: Vec<u16> = exe.as_os_str().encode_wide().chain([0]).collect();
    let (verb, arg) = (wide("runas"), wide(ARG));
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: verb.as_ptr(),
        lpFile: file.as_ptr(),
        lpParameters: arg.as_ptr(),
        nShow: SW_HIDE,
        ..Default::default()
    };
    // SAFETY: the strings are NUL-terminated and outlive the call.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        // SAFETY: no arguments.
        return match unsafe { GetLastError() } {
            ERROR_CANCELLED => Ok(None),
            e => Err(format!("couldn't start it, error {e}")),
        };
    }
    if info.hProcess.is_null() {
        return Err("couldn't wait for it".into());
    }
    let mut code = 0;
    // SAFETY: the process's handle, closed once it's done with. A minute is
    // far longer than it takes.
    let finished = unsafe {
        let finished = WaitForSingleObject(info.hProcess, 60_000) == WAIT_OBJECT_0
            && GetExitCodeProcess(info.hProcess, &mut code) != 0;
        CloseHandle(info.hProcess);
        finished
    };
    if finished {
        Ok(Some(code))
    } else {
        Err("it didn't finish".into())
    }
}

fn message(text: &str, style: MESSAGEBOX_STYLE) -> i32 {
    let (text, title) = (wide(text), wide("snapr"));
    // SAFETY: the strings are NUL-terminated and outlive the call.
    unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), style) }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

/// `s` as an NvAPI_UnicodeString, cut short if need be.
fn text(s: &str) -> Text {
    let mut text = [0; 2048];
    for (to, from) in text.iter_mut().zip(s.encode_utf16().take(2047)) {
        *to = from;
    }
    text
}
