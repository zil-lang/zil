//! Audited raw LLVM C API boundary (LLVM tag llvmorg-23.1.4).
//! Invariants: every owned handle is released once; module dies before context;
//! ParseIR consumes its memory buffer even on failure; target refs are borrowed;
//! all LLVM work for one unit stays on one thread. No raw handle is Send/Sync.
use super::{
    Config, Error, ErrorKind, FunctionMerging, Object, Optimization, Receipt, RelocationModel,
};
enum Input<'a> {
    #[cfg(feature = "text-reference")]
    Text(&'a str),
    Structured(&'a crate::model::Module),
}
use std::{
    ffi::{CStr, CString, c_char, c_int, c_uint, c_void},
    ptr,
    sync::OnceLock,
    time::Instant,
};

type Handle = *mut c_void;
unsafe extern "C" {
    fn LLVMGetVersion(major: *mut c_uint, minor: *mut c_uint, patch: *mut c_uint);
    fn LLVMInitializeX86TargetInfo();
    fn LLVMInitializeX86Target();
    fn LLVMInitializeX86TargetMC();
    fn LLVMInitializeX86AsmPrinter();
    fn LLVMInitializeX86AsmParser();
    fn LLVMContextCreate() -> Handle;
    fn LLVMContextDispose(ctx: Handle);
    #[cfg(feature = "text-reference")]
    fn LLVMCreateMemoryBufferWithMemoryRangeCopy(
        data: *const c_char,
        len: usize,
        name: *const c_char,
    ) -> Handle;
    #[cfg(feature = "text-reference")]
    fn LLVMParseIRInContext(
        ctx: Handle,
        buffer: Handle,
        module: *mut Handle,
        error: *mut *mut c_char,
    ) -> c_int;
    fn LLVMDisposeModule(module: Handle);
    fn LLVMVerifyModule(module: Handle, action: c_int, error: *mut *mut c_char) -> c_int;
    fn LLVMDisposeMessage(message: *mut c_char);
    fn LLVMGetTarget(module: Handle) -> *const c_char;
    fn LLVMGetDataLayoutStr(module: Handle) -> *const c_char;
    fn LLVMGetTargetFromTriple(
        triple: *const c_char,
        target: *mut Handle,
        error: *mut *mut c_char,
    ) -> c_int;
    fn LLVMCreateTargetMachine(
        target: Handle,
        triple: *const c_char,
        cpu: *const c_char,
        features: *const c_char,
        opt: c_int,
        reloc: c_int,
        model: c_int,
    ) -> Handle;
    fn LLVMDisposeTargetMachine(machine: Handle);
    fn LLVMCreateTargetDataLayout(machine: Handle) -> Handle;
    fn LLVMDisposeTargetData(layout: Handle);
    fn LLVMCopyStringRepOfTargetData(layout: Handle) -> *mut c_char;
    fn LLVMPointerSize(layout: Handle) -> c_uint;
    fn LLVMByteOrder(layout: Handle) -> c_int;
    fn LLVMSetModuleDataLayout(module: Handle, layout: Handle);
    fn LLVMCreatePassBuilderOptions() -> Handle;
    fn LLVMDisposePassBuilderOptions(options: Handle);
    fn LLVMPassBuilderOptionsSetVerifyEach(options: Handle, value: c_int);
    fn LLVMPassBuilderOptionsSetLoopInterleaving(options: Handle, value: c_int);
    fn LLVMPassBuilderOptionsSetLoopVectorization(options: Handle, value: c_int);
    fn LLVMPassBuilderOptionsSetSLPVectorization(options: Handle, value: c_int);
    fn LLVMPassBuilderOptionsSetMergeFunctions(options: Handle, value: c_int);
    fn LLVMRunPasses(
        module: Handle,
        pipeline: *const c_char,
        machine: Handle,
        options: Handle,
    ) -> Handle;
    fn LLVMGetErrorMessage(error: Handle) -> *mut c_char;
    fn LLVMDisposeErrorMessage(message: *mut c_char);
    fn LLVMTargetMachineEmitToMemoryBuffer(
        machine: Handle,
        module: Handle,
        filetype: c_int,
        error: *mut *mut c_char,
        buffer: *mut Handle,
    ) -> c_int;
    fn LLVMGetBufferStart(buffer: Handle) -> *const c_char;
    fn LLVMGetBufferSize(buffer: Handle) -> usize;
    fn LLVMDisposeMemoryBuffer(buffer: Handle);
}

// These wrappers are deliberately private. Raw pointers auto-prevent Send/Sync.
macro_rules! owned {
    ($name:ident, $dispose:ident) => {
        struct $name(Handle);
        impl Drop for $name {
            fn drop(&mut self) {
                if !self.0.is_null() {
                    // SAFETY: this wrapper exclusively owns the matching handle.
                    unsafe { $dispose(self.0) }
                }
            }
        }
    };
}
owned!(Context, LLVMContextDispose);
owned!(Module, LLVMDisposeModule);
owned!(Machine, LLVMDisposeTargetMachine);
owned!(Layout, LLVMDisposeTargetData);
owned!(PassOptions, LLVMDisposePassBuilderOptions);
owned!(Buffer, LLVMDisposeMemoryBuffer);
mod builder;

/// Process-wide availability outcome for the optional WebAssembly LLVM target.
#[derive(Clone, Debug, PartialEq, Eq)]
enum WasmTargetStatus {
    /// All five WebAssembly initializer symbols were resolved from the already-loaded
    /// `libLLVM-23.so` DSO and invoked during the single process-level registry barrier.
    Registered,
    /// Cleanly absent (e.g. X86-only LLVM DSO or non-Linux-x86_64 host).
    MissingComponent(String),
    /// Partial/corrupt symbol set or DSO ownership mismatch; zero initializers invoked.
    IncompleteOrCorrupt(String),
}

/// Process-wide TargetRegistry state initialized once behind a single `OnceLock` barrier.
/// LLVM 23.1.4's `TargetRegistry` forbids concurrent registration while another thread
/// queries targets, so X86 and optional WebAssembly registration both complete here before
/// any worker performs `LLVMGetTargetFromTriple`.
struct RegistryState {
    wasm: WasmTargetStatus,
}

static REGISTRY: OnceLock<RegistryState> = OnceLock::new();

#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
const WASM_INIT_SYMBOL_NAMES: [&CStr; 5] = [
    c"LLVMInitializeWebAssemblyTargetInfo",
    c"LLVMInitializeWebAssemblyTarget",
    c"LLVMInitializeWebAssemblyTargetMC",
    c"LLVMInitializeWebAssemblyAsmPrinter",
    c"LLVMInitializeWebAssemblyAsmParser",
];

/// Pure classification of the five WebAssembly initializer symbols:
/// - 0 found -> `MissingComponent` (normal X86-only package -> `Unsupported`).
/// - 5 found and all verified inside the same loaded DSO -> returns `Ok([ptr; 5])`.
/// - 1..=4 found or any symbol resolves outside the loaded DSO -> `IncompleteOrCorrupt`
///   (caller MUST NOT invoke any initializer, preventing half-registration).
#[cfg(any(test, all(target_os = "linux", target_arch = "x86_64")))]
fn classify_wasm_init_symbols(
    resolved: [Option<*const c_void>; 5],
    in_same_dso: impl Fn(*const c_void) -> bool,
) -> Result<[*const c_void; 5], WasmTargetStatus> {
    let mut present = 0usize;
    let mut missing: Vec<&str> = Vec::new();
    let mut foreign: Vec<&str> = Vec::new();
    let mut ptrs = [ptr::null(); 5];
    for (idx, sym) in resolved.iter().enumerate() {
        let name = WASM_INIT_SYMBOL_NAMES[idx].to_str().unwrap_or("wasm_init");
        match sym {
            Some(p) if !p.is_null() => {
                present += 1;
                if !in_same_dso(*p) {
                    foreign.push(name);
                } else {
                    ptrs[idx] = *p;
                }
            }
            _ => missing.push(name),
        }
    }
    if present == 0 {
        return Err(WasmTargetStatus::MissingComponent(
            "loaded LLVM library does not include the WebAssembly target component".into(),
        ));
    }
    if !foreign.is_empty() {
        return Err(WasmTargetStatus::IncompleteOrCorrupt(format!(
            "WebAssembly LLVM initializer symbol(s) resolved outside the loaded LLVM DSO: {}",
            foreign.join(", ")
        )));
    }
    if !missing.is_empty() {
        return Err(WasmTargetStatus::IncompleteOrCorrupt(format!(
            "incomplete WebAssembly LLVM target component (missing {}); refusing partial registration",
            missing.join(", ")
        )));
    }
    Ok(ptrs)
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
fn probe_and_init_wasm_from_loaded_llvm() -> WasmTargetStatus {
    const RTLD_NOW: c_int = 2;
    const RTLD_NOLOAD: c_int = 4;

    #[repr(C)]
    struct DlInfo {
        filename: *const c_char,
        base: *mut c_void,
        symbol: *const c_char,
        address: *mut c_void,
    }
    #[link(name = "dl")]
    unsafe extern "C" {
        fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
        fn dlopen(filename: *const c_char, flags: c_int) -> Handle;
        fn dlsym(handle: Handle, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: Handle) -> c_int;
    }

    struct DlHandle(Handle);
    impl Drop for DlHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was acquired via dlopen(RTLD_NOW | RTLD_NOLOAD) and is closed once.
                unsafe {
                    let _ = dlclose(self.0);
                }
            }
        }
    }

    let mut ver_info = DlInfo {
        filename: ptr::null(),
        base: ptr::null_mut(),
        symbol: ptr::null(),
        address: ptr::null_mut(),
    };
    // SAFETY: LLVMGetVersion is a directly linked symbol inside the loaded libLLVM DSO.
    if unsafe { dladdr(LLVMGetVersion as *const () as *const c_void, &mut ver_info) } == 0
        || ver_info.filename.is_null()
        || ver_info.base.is_null()
    {
        return WasmTargetStatus::IncompleteOrCorrupt(
            "cannot locate loaded LLVM shared object via dladdr".into(),
        );
    }

    // SAFETY: ver_info.filename is loader-owned NUL-terminated path of the already-loaded DSO.
    // RTLD_NOLOAD guarantees we never load any new shared library from disk.
    let raw_handle = unsafe { dlopen(ver_info.filename, RTLD_NOW | RTLD_NOLOAD) };
    if raw_handle.is_null() {
        return WasmTargetStatus::IncompleteOrCorrupt(
            "failed to open handle to already-loaded LLVM shared object via RTLD_NOLOAD".into(),
        );
    }
    let handle = DlHandle(raw_handle);

    let mut resolved: [Option<*const c_void>; 5] = [None; 5];
    for (idx, sym_name) in WASM_INIT_SYMBOL_NAMES.iter().enumerate() {
        // SAFETY: handle is valid for the already-loaded libLLVM DSO; sym_name is NUL-terminated.
        let p = unsafe { dlsym(handle.0, sym_name.as_ptr()) };
        if !p.is_null() {
            resolved[idx] = Some(p.cast_const());
        }
    }

    let loaded_base = ver_info.base;
    let in_same_dso = |sym_ptr: *const c_void| -> bool {
        let mut sym_info = DlInfo {
            filename: ptr::null(),
            base: ptr::null_mut(),
            symbol: ptr::null(),
            address: ptr::null_mut(),
        };
        // SAFETY: sym_ptr is a non-null symbol address returned by dlsym on handle.0.
        unsafe { dladdr(sym_ptr, &mut sym_info) != 0 && sym_info.base == loaded_base }
    };

    match classify_wasm_init_symbols(resolved, in_same_dso) {
        Ok(ptrs) => {
            // SAFETY: all 5 initializers have exact signature `extern "C" fn()`, belong to
            // the verified already-loaded pinned LLVM 23.1.4 DSO, and are invoked inside the
            // single process-level OnceLock before any TargetRegistry lookup can occur.
            unsafe {
                for p in ptrs {
                    let init_fn: unsafe extern "C" fn() = std::mem::transmute(p);
                    init_fn();
                }
            }
            WasmTargetStatus::Registered
        }
        Err(status) => status,
    }
}

#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
fn probe_and_init_wasm_from_loaded_llvm() -> WasmTargetStatus {
    WasmTargetStatus::MissingComponent(
        "WebAssembly LLVM API target is currently supported on Linux x86_64 hosts only".into(),
    )
}

fn ensure_targets_initialized() -> &'static RegistryState {
    REGISTRY.get_or_init(|| {
        // SAFETY: single process-wide initialization barrier before any worker lookups.
        unsafe {
            LLVMInitializeX86TargetInfo();
            LLVMInitializeX86Target();
            LLVMInitializeX86TargetMC();
            LLVMInitializeX86AsmPrinter();
            LLVMInitializeX86AsmParser();
        }
        let wasm = probe_and_init_wasm_from_loaded_llvm();
        RegistryState { wasm }
    })
}

fn error(kind: ErrorKind, message: impl Into<String>) -> Error {
    Error {
        kind,
        message: message.into(),
    }
}
fn check(cancelled: &(dyn Fn() -> bool + Sync)) -> Result<(), Error> {
    if cancelled() {
        Err(error(ErrorKind::Cancelled, "cancelled between LLVM phases"))
    } else {
        Ok(())
    }
}
fn nanos(start: Instant) -> u64 {
    start.elapsed().as_nanos().min(u64::MAX as u128) as u64
}
// Only called for LLVM-owned, NUL-terminated strings while their owner is alive.
unsafe fn text(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        // SAFETY: callers obtain strings from the pinned LLVM C API.
        unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned()
    }
}
unsafe fn take_message(p: *mut c_char) -> String {
    // SAFETY: p is an LLVM message, or NULL, and consumed exactly once.
    let result = unsafe { text(p) };
    if !p.is_null() {
        unsafe { LLVMDisposeMessage(p) };
    }
    result
}
fn verify(module: &Module) -> Result<(), Error> {
    let mut msg = ptr::null_mut();
    // SAFETY: module/context are live. ReturnStatusAction=2 avoids abort-on-error.
    let failed = unsafe { LLVMVerifyModule(module.0, 2, &mut msg) };
    let message = unsafe { take_message(msg) };
    if failed != 0 {
        Err(error(ErrorKind::Verify, message))
    } else {
        Ok(())
    }
}

#[cfg(feature = "text-reference")]
pub(super) fn compile(
    ir: &str,
    config: &Config<'_>,
    function_merging: FunctionMerging,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Object, Error> {
    compile_input(Input::Text(ir), config, function_merging, cancelled)
}
pub(super) fn compile_module(
    module: &crate::model::Module,
    config: &Config<'_>,
    function_merging: FunctionMerging,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Object, Error> {
    compile_input(
        Input::Structured(module),
        config,
        function_merging,
        cancelled,
    )
}
pub(super) fn check_config(config: &Config<'_>) -> Result<[u32; 3], Error> {
    match config.triple {
        "x86_64-unknown-linux-gnu" | "x86_64-pc-windows-msvc" => {
            if config.cpu != "x86-64"
                || !config.features.is_empty()
                || config.relocation != RelocationModel::Pic
                || config.pointer_bytes != 8
            {
                return Err(error(
                    ErrorKind::Target,
                    "x86_64 LLVM API configuration violates the checked x64 profile",
                ));
            }
        }
        "wasm32-unknown-unknown" => {
            if config.cpu != "mvp"
                || config.features != "+mutable-globals,+sign-ext,+nontrapping-fptoint,+bulk-memory"
                || config.relocation != RelocationModel::Static
                || config.pointer_bytes != 4
            {
                return Err(error(
                    ErrorKind::Target,
                    "wasm32 LLVM API configuration violates the checked mvp+features Static profile",
                ));
            }
        }
        _ => {
            return Err(error(
                ErrorKind::Target,
                format!(
                    "LLVM API does not support target triple '{}'",
                    config.triple
                ),
            ));
        }
    }
    let mut version = [0; 3];
    // SAFETY: distinct, initialized u32 outputs. No target initialization needed.
    unsafe { LLVMGetVersion(&mut version[0], &mut version[1], &mut version[2]) };
    if version != super::LLVM_VERSION_COMPONENTS {
        return Err(error(
            ErrorKind::Version,
            format!("expected LLVM {}, got {version:?}", super::LLVM_VERSION),
        ));
    }
    Ok(version)
}

/// Report the actual shared object containing the C API symbol, not an
/// environment-variable guess. Only used by the opt-in trusted local cache.
#[cfg(target_os = "linux")]
pub(super) fn runtime_library() -> Result<std::path::PathBuf, Error> {
    #[repr(C)]
    struct DlInfo {
        filename: *const c_char,
        base: *mut c_void,
        symbol: *const c_char,
        address: *mut c_void,
    }
    #[link(name = "dl")]
    unsafe extern "C" {
        fn dladdr(address: *const c_void, info: *mut DlInfo) -> c_int;
    }
    let mut info = DlInfo {
        filename: ptr::null(),
        base: ptr::null_mut(),
        symbol: ptr::null(),
        address: ptr::null_mut(),
    };
    // SAFETY: symbol belongs to the linked shared object, info is correctly
    // laid out and writable. The loader-owned filename lives with the DSO.
    if unsafe { dladdr(LLVMGetVersion as *const () as *const c_void, &mut info) } == 0
        || info.filename.is_null()
    {
        return Err(error(
            ErrorKind::Unavailable,
            "cannot identify loaded LLVM library",
        ));
    }
    use std::os::unix::ffi::OsStrExt;
    let bytes = unsafe { CStr::from_ptr(info.filename) }.to_bytes();
    std::fs::canonicalize(std::ffi::OsStr::from_bytes(bytes)).map_err(|e| {
        error(
            ErrorKind::Unavailable,
            format!("cannot identify loaded LLVM library: {e}"),
        )
    })
}

#[cfg(target_os = "windows")]
pub(super) fn runtime_library() -> Result<std::path::PathBuf, Error> {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(module_name: *const u16) -> Handle;
        fn GetProcAddress(module: Handle, proc_name: *const c_char) -> *const c_void;
        fn GetModuleFileNameW(module: Handle, filename: *mut u16, size: u32) -> u32;
    }

    // Query the already-loaded LLVM-C.dll directly (avoiding GetModuleHandleExW
    // FROM_ADDRESS, which on PE/MSVC can resolve to the executable's IAT thunk).
    let dll_name: Vec<u16> = "LLVM-C.dll\0".encode_utf16().collect();
    // SAFETY: dll_name is NUL-terminated UTF-16; GetModuleHandleW does not alter refcount.
    let module = unsafe { GetModuleHandleW(dll_name.as_ptr()) };
    if module.is_null() {
        return Err(error(
            ErrorKind::Unavailable,
            "cannot identify loaded LLVM-C.dll module handle",
        ));
    }
    // Confirm the loaded LLVM-C.dll actually exports LLVMGetVersion.
    if unsafe { GetProcAddress(module, c"LLVMGetVersion".as_ptr()) }.is_null() {
        return Err(error(
            ErrorKind::Unavailable,
            "loaded LLVM-C.dll does not export LLVMGetVersion",
        ));
    }

    let mut buf = vec![0u16; 32768];
    // SAFETY: buf is writable for buf.len() UTF-16 code units.
    let len = unsafe { GetModuleFileNameW(module, buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len >= buf.len() {
        return Err(error(
            ErrorKind::Unavailable,
            "cannot query loaded LLVM-C.dll path",
        ));
    }
    let path = std::path::PathBuf::from(OsString::from_wide(&buf[..len]));
    std::fs::canonicalize(&path).map_err(|e| {
        error(
            ErrorKind::Unavailable,
            format!("cannot canonicalize loaded LLVM-C.dll path: {e}"),
        )
    })
}

/// Thread-confined reusable LLVM target machine, data layout, and pass options.
/// Each [`compile_module`] call still creates and disposes a fresh `LLVMContext`
/// and `LLVMModule`, preserving strict isolation and deterministic teardown.
pub(super) struct NativeSession {
    // Field drop order matters: PassOptions & Layout drop before Machine.
    opts: PassOptions,
    layout: Layout,
    machine: Machine,
    data_layout: String,
    triple: String,
    cpu: String,
    features: String,
    relocation: RelocationModel,
    optimization: Optimization,
    function_merging: FunctionMerging,
}

impl NativeSession {
    pub(super) fn new(
        config: &Config<'_>,
        function_merging: FunctionMerging,
    ) -> Result<Self, Error> {
        check_config(config)?;
        if config.optimization != Optimization::O2 && function_merging != FunctionMerging::Disabled
        {
            return Err(error(ErrorKind::Optimize, "function merging requires O2"));
        }
        let registry = ensure_targets_initialized();
        if config.triple == "wasm32-unknown-unknown" {
            match &registry.wasm {
                WasmTargetStatus::Registered => {}
                WasmTargetStatus::MissingComponent(msg) => {
                    return Err(error(ErrorKind::Unsupported, msg.clone()));
                }
                WasmTargetStatus::IncompleteOrCorrupt(msg) => {
                    return Err(error(ErrorKind::Target, msg.clone()));
                }
            }
        }
        let triple =
            CString::new(config.triple).map_err(|e| error(ErrorKind::Target, e.to_string()))?;
        let cpu = CString::new(config.cpu).map_err(|e| error(ErrorKind::Target, e.to_string()))?;
        let features =
            CString::new(config.features).map_err(|e| error(ErrorKind::Target, e.to_string()))?;
        let mut target = ptr::null_mut();
        let mut msg = ptr::null_mut();
        let failed = unsafe { LLVMGetTargetFromTriple(triple.as_ptr(), &mut target, &mut msg) };
        let message = unsafe { take_message(msg) };
        if failed != 0 || target.is_null() {
            return Err(error(ErrorKind::Target, message));
        }
        let optimized = config.optimization == Optimization::O2;
        // Explicit CPU, features, and relocation model; never inherit host features.
        // Default code model = 0.
        let machine = Machine(unsafe {
            LLVMCreateTargetMachine(
                target,
                triple.as_ptr(),
                cpu.as_ptr(),
                features.as_ptr(),
                if optimized { 2 } else { 0 },
                config.relocation.llvm_enum(),
                0,
            )
        });
        if machine.0.is_null() {
            return Err(error(ErrorKind::Target, "cannot create target machine"));
        }
        let layout = Layout(unsafe { LLVMCreateTargetDataLayout(machine.0) });
        if layout.0.is_null() {
            return Err(error(ErrorKind::Target, "missing target data layout"));
        }
        // LLVMLittleEndian=1; verify target pointer size matches the requested profile.
        let actual_ptr_bytes = unsafe { LLVMPointerSize(layout.0) };
        let actual_byte_order = unsafe { LLVMByteOrder(layout.0) };
        if actual_ptr_bytes != config.pointer_bytes || actual_byte_order != 1 {
            return Err(error(
                ErrorKind::Target,
                format!(
                    "target data layout violates checked profile (expected {}-byte little-endian, got {}-byte order={})",
                    config.pointer_bytes, actual_ptr_bytes, actual_byte_order
                ),
            ));
        }
        let data_layout = unsafe { take_message(LLVMCopyStringRepOfTargetData(layout.0)) };
        let opts = PassOptions(unsafe { LLVMCreatePassBuilderOptions() });
        if opts.0.is_null() {
            return Err(error(ErrorKind::Optimize, "cannot create pass options"));
        }
        unsafe {
            LLVMPassBuilderOptionsSetVerifyEach(opts.0, 0);
            LLVMPassBuilderOptionsSetLoopInterleaving(opts.0, i32::from(optimized));
            LLVMPassBuilderOptionsSetLoopVectorization(opts.0, i32::from(optimized));
            LLVMPassBuilderOptionsSetSLPVectorization(opts.0, i32::from(optimized));
            // LLVM's aliases option remains false. Do not add unnamed_addr: emitted
            // canonical functions keep their address identity and external names.
            LLVMPassBuilderOptionsSetMergeFunctions(
                opts.0,
                i32::from(function_merging != FunctionMerging::Disabled),
            );
        }
        Ok(Self {
            opts,
            layout,
            machine,
            data_layout,
            triple: config.triple.to_owned(),
            cpu: config.cpu.to_owned(),
            features: config.features.to_owned(),
            relocation: config.relocation,
            optimization: config.optimization,
            function_merging,
        })
    }

    pub(super) fn compile_module(
        &self,
        module: &crate::model::Module,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Object, Error> {
        self.compile_input_inner(Input::Structured(module), cancelled)
    }

    fn compile_input_inner(
        &self,
        input: Input<'_>,
        cancelled: &(dyn Fn() -> bool + Sync),
    ) -> Result<Object, Error> {
        let start = Instant::now();
        check(cancelled)?;
        // SAFETY below: handles never leave this thread, owned guards release in
        // reverse order (module before context), and C string inputs stay alive.
        let context = Context(unsafe { LLVMContextCreate() });
        if context.0.is_null() {
            return Err(error(ErrorKind::Emit, "LLVMContextCreate returned NULL"));
        }
        let (module, input_kind, preflight_ns, builder_ns, parse_ns) = match input {
            #[cfg(feature = "text-reference")]
            Input::Text(ir) => {
                let t = Instant::now();
                // LLVMParseIRInContext consumes its buffer on success and failure.
                let buffer = unsafe {
                    LLVMCreateMemoryBufferWithMemoryRangeCopy(
                        ir.as_ptr().cast(),
                        ir.len(),
                        c"zil-unit".as_ptr(),
                    )
                };
                if buffer.is_null() {
                    return Err(error(ErrorKind::Parse, "cannot allocate IR buffer"));
                }
                let mut raw = ptr::null_mut();
                let mut msg = ptr::null_mut();
                let failed = unsafe { LLVMParseIRInContext(context.0, buffer, &mut raw, &mut msg) };
                let module = Module(raw);
                let message = unsafe { take_message(msg) };
                if failed != 0 || module.0.is_null() {
                    return Err(error(ErrorKind::Parse, message));
                }
                (module, "llvm-text", 0, 0, nanos(t))
            }
            Input::Structured(program) => {
                if program.triple != self.triple {
                    return Err(error(
                        ErrorKind::Target,
                        "structured module target differs from configuration",
                    ));
                }
                let t = Instant::now();
                let schedule = crate::preflight::validate(program)
                    .map_err(|message| error(ErrorKind::Verify, message))?;
                let preflight_ns = nanos(t);
                check(cancelled)?;
                let t = Instant::now();
                let module =
                    builder::build(context.0, program, self.layout.0, &schedule, cancelled)?;
                (module, "builder", preflight_ns, nanos(t), 0)
            }
        };
        verify(&module)?;
        check(cancelled)?;
        if unsafe { text(LLVMGetTarget(module.0)) } != self.triple {
            return Err(error(
                ErrorKind::Target,
                "IR target differs from the verified target configuration",
            ));
        }
        let previous = unsafe { text(LLVMGetDataLayoutStr(module.0)) };
        if !previous.is_empty() && previous != self.data_layout {
            return Err(error(
                ErrorKind::Target,
                "IR data layout differs from target machine",
            ));
        }
        unsafe { LLVMSetModuleDataLayout(module.0, self.layout.0) };
        let optimized = self.optimization == Optimization::O2;
        let pipeline = match (optimized, self.function_merging) {
            (false, _) => c"default<O0>",
            (true, FunctionMerging::BeforeAndAfter) => c"mergefunc,default<O2>",
            (true, _) => c"default<O2>",
        };
        let t = Instant::now();
        let failure =
            unsafe { LLVMRunPasses(module.0, pipeline.as_ptr(), self.machine.0, self.opts.0) };
        if !failure.is_null() {
            // GetErrorMessage consumes LLVMErrorRef; different message disposer.
            let msg = unsafe { LLVMGetErrorMessage(failure) };
            let message = unsafe { text(msg) };
            if !msg.is_null() {
                unsafe { LLVMDisposeErrorMessage(msg) };
            }
            return Err(error(ErrorKind::Optimize, message));
        }
        let optimize_ns = nanos(t);
        verify(&module)?;
        check(cancelled)?;
        let t = Instant::now();
        let mut object = ptr::null_mut();
        let mut msg = ptr::null_mut();
        // LLVMObjectFile=1. No file is created until the full object is returned.
        let failed = unsafe {
            LLVMTargetMachineEmitToMemoryBuffer(self.machine.0, module.0, 1, &mut msg, &mut object)
        };
        let object = Buffer(object);
        let message = unsafe { take_message(msg) };
        if failed != 0 || object.0.is_null() {
            return Err(error(ErrorKind::Emit, message));
        }
        let len = unsafe { LLVMGetBufferSize(object.0) };
        let ptr = unsafe { LLVMGetBufferStart(object.0) };
        if len == 0 || len > isize::MAX as usize || ptr.is_null() {
            return Err(error(ErrorKind::Emit, "invalid object buffer"));
        }
        // SAFETY: immutable borrowed byte range from a live LLVM memory buffer.
        let bytes = unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }.to_vec();
        let emit_ns = nanos(t);
        check(cancelled)?;
        Ok(Object {
            bytes,
            receipt: Receipt {
                llvm_version: super::LLVM_VERSION.into(),
                triple: self.triple.clone(),
                cpu: self.cpu.clone(),
                features: self.features.clone(),
                data_layout: self.data_layout.clone(),
                pipeline: super::pipeline_identity(self.optimization, self.function_merging).into(),
                relocation: self.relocation.as_str().into(),
                code_model: "default".into(),
                verify_before_after: true,
                input_kind: input_kind.into(),
                preflight_ns,
                builder_ns,
                parse_ns,
                optimize_ns,
                emit_ns,
                total_ns: nanos(start),
            },
        })
    }
}

fn compile_input(
    input: Input<'_>,
    config: &Config<'_>,
    function_merging: FunctionMerging,
    cancelled: &(dyn Fn() -> bool + Sync),
) -> Result<Object, Error> {
    check(cancelled)?;
    let session = NativeSession::new(config, function_merging)?;
    session.compile_input_inner(input, cancelled)
}

#[cfg(test)]
mod registry_tests {
    use super::*;

    #[test]
    fn classify_wasm_symbols_missing_all_reports_missing_component() {
        let res = classify_wasm_init_symbols([None; 5], |_| true);
        assert!(matches!(res, Err(WasmTargetStatus::MissingComponent(_))));
    }

    #[test]
    fn classify_wasm_symbols_single_missing_rejects_without_half_registration() {
        let dummy = 0x1000usize as *const c_void;
        for missing_idx in 0..5 {
            let mut syms = [Some(dummy); 5];
            syms[missing_idx] = None;
            let res = classify_wasm_init_symbols(syms, |_| true);
            assert!(
                matches!(res, Err(WasmTargetStatus::IncompleteOrCorrupt(ref m)) if m.contains("refusing partial registration")),
                "missing index {missing_idx} must refuse partial registration, got {res:?}"
            );
        }
    }

    #[test]
    fn classify_wasm_symbols_foreign_dso_symbol_is_rejected() {
        let local = 0x1000usize as *const c_void;
        let foreign = 0x2000usize as *const c_void;
        let syms = [
            Some(local),
            Some(local),
            Some(foreign),
            Some(local),
            Some(local),
        ];
        let res = classify_wasm_init_symbols(syms, |p| p == local);
        assert!(
            matches!(res, Err(WasmTargetStatus::IncompleteOrCorrupt(ref m)) if m.contains("outside the loaded LLVM DSO")),
            "foreign DSO symbol must be rejected, got {res:?}"
        );
    }

    #[test]
    fn classify_wasm_symbols_complete_same_dso_succeeds() {
        let dummy = 0x1000usize as *const c_void;
        let res = classify_wasm_init_symbols([Some(dummy); 5], |p| p == dummy);
        assert_eq!(res, Ok([dummy; 5]));
    }
}
