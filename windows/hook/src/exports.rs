use std::{
    cell::Cell,
    ptr::{copy_nonoverlapping, null_mut},
    slice,
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_ALREADY_INITIALIZED, ERROR_GEN_FAILURE, ERROR_INVALID_DATA,
        ERROR_INVALID_PARAMETER, ERROR_INVALID_STATE, ERROR_SUCCESS,
    },
    System::LibraryLoader::{
        GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW,
    },
};

use crate::{
    lifecycle, process,
    wire::{FLAG_TASKBAR, Phase, REQUEST_LEN, RESPONSE_LEN, Request, Response},
};

pub(crate) type Start = unsafe extern "system" fn(*const u8, u32, *mut u8, u32) -> u32;
pub(crate) type Release = unsafe extern "system" fn(*mut u8, u32) -> u32;

thread_local! {
    static SESSION: Cell<Option<Request>> = const { Cell::new(None) };
}

/// The caller owns both buffers for the declared lengths and calls from the fixture GUI thread.
#[unsafe(no_mangle)]
unsafe extern "system" fn BackstageFixtureHookStartV1(
    request: *const u8,
    request_size: u32,
    response: *mut u8,
    response_size: u32,
) -> u32 {
    if request.is_null()
        || request_size as usize != REQUEST_LEN
        || !valid_output(response, response_size)
    {
        return ERROR_INVALID_PARAMETER;
    }
    let bytes = unsafe { slice::from_raw_parts(request, REQUEST_LEN) };
    let result = start(bytes);
    emit(result, response)
}

fn start(bytes: &[u8]) -> Result<[u8; RESPONSE_LEN], u32> {
    let request = Request::decode(bytes).map_err(|_| ERROR_INVALID_DATA)?;
    let current = process::current_identity().map_err(|_| ERROR_ACCESS_DENIED)?;
    request
        .validate_identity(current.pid, current.machine, current.birth)
        .map_err(|_| ERROR_ACCESS_DENIED)?;
    if SESSION.get().is_some() {
        return Err(ERROR_ALREADY_INITIALIZED);
    }

    // Keep callback code mapped for the lifetime of the process, including a failed release.
    let mut module = null_mut();
    let address = BackstageFixtureHookStartV1 as *const () as *const u16;
    process::check(unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_PIN,
            address,
            &mut module,
        )
    })
    .map_err(|_| ERROR_GEN_FAILURE)?;
    lifecycle::start(request.bounds, request.flags & FLAG_TASKBAR != 0)
        .map_err(|_| ERROR_GEN_FAILURE)?;
    SESSION.set(Some(request));
    let ready = response(request, Phase::Ready);
    if ready.is_err() {
        let _ = release();
    }
    ready
}

/// The caller owns the output buffer and calls on the same GUI thread as startup.
#[unsafe(no_mangle)]
unsafe extern "system" fn BackstageFixtureHookReleaseV1(
    response: *mut u8,
    response_size: u32,
) -> u32 {
    if !valid_output(response, response_size) {
        return ERROR_INVALID_PARAMETER;
    }
    emit(release(), response)
}

fn release() -> Result<[u8; RESPONSE_LEN], u32> {
    let request = SESSION.get().ok_or(ERROR_INVALID_STATE)?;
    lifecycle::release().map_err(|_| ERROR_GEN_FAILURE)?;
    SESSION.set(None);
    response(request, Phase::Released)
}

fn response(request: Request, phase: Phase) -> Result<[u8; RESPONSE_LEN], u32> {
    let qpc = process::qpc().map_err(|_| ERROR_GEN_FAILURE)?;
    Response {
        capability: request.capability,
        pid: request.pid,
        machine: request.machine,
        phase,
        birth: request.birth,
        qpc,
    }
    .encode()
    .map_err(|_| ERROR_INVALID_DATA)
}

fn valid_output(response: *mut u8, size: u32) -> bool {
    !response.is_null() && size as usize == RESPONSE_LEN
}

fn emit(result: Result<[u8; RESPONSE_LEN], u32>, buffer: *mut u8) -> u32 {
    match result {
        Ok(response) => {
            unsafe { copy_nonoverlapping(response.as_ptr(), buffer, response.len()) };
            ERROR_SUCCESS
        }
        Err(code) => code,
    }
}
