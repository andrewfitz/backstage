use crate::{
    Audio, Backend, BackendError, BackendMode, BackendResult, Containment, LaunchProfile,
    LaunchRequest, RequestedMode, Strictness,
};

#[derive(Debug, Clone, Eq, PartialEq)]
pub struct LaunchSelection {
    pub mode: BackendMode,
    pub reason: String,
    pub profile: LaunchProfile,
}

pub fn select_backend(
    request: &LaunchRequest,
    display: Option<&dyn Backend>,
    isolated: Option<&dyn Backend>,
) -> BackendResult<LaunchSelection> {
    select_backend_with(
        request,
        || display.ok_or_else(|| unavailable(BackendMode::Display)),
        || isolated.ok_or_else(|| unavailable(BackendMode::Isolated)),
    )
}

pub fn select_backend_with<'a>(
    request: &LaunchRequest,
    display: impl FnOnce() -> BackendResult<&'a dyn Backend>,
    isolated: impl FnOnce() -> BackendResult<&'a dyn Backend>,
) -> BackendResult<LaunchSelection> {
    if request.display.is_some() && request.mode == RequestedMode::Isolated {
        return Err(BackendError::new("--display requires display mode").needs("display"));
    }
    match request.mode {
        RequestedMode::Display => select(
            request,
            display(),
            BackendMode::Display,
            "display mode requested",
        ),
        RequestedMode::Isolated => select(
            request,
            isolated(),
            BackendMode::Isolated,
            "isolated mode requested",
        ),
        RequestedMode::Automatic if request.display.is_some() => select(
            request,
            display(),
            BackendMode::Display,
            "--display requires display mode",
        ),
        RequestedMode::Automatic if request.strictness != Strictness::BestEffort => select(
            request,
            isolated(),
            BackendMode::Isolated,
            "strict containment requested",
        )
        .or_else(|isolated_error| {
            select(
                request,
                display(),
                BackendMode::Display,
                &isolated_error.error,
            )
            .map_err(|display_error| combined(display_error, &isolated_error))
        }),
        RequestedMode::Automatic => {
            let display_selection = select(
                request,
                display(),
                BackendMode::Display,
                "hidden display available",
            );
            match display_selection {
                Ok(selection) if !selection.profile.requires_real_input => Ok(selection),
                Ok(selection) => select(
                    request,
                    isolated(),
                    BackendMode::Isolated,
                    "application matched the isolated-mode preference",
                )
                .or(Ok(selection)),
                Err(display_error) => select(
                    request,
                    isolated(),
                    BackendMode::Isolated,
                    &display_error.error,
                )
                .map_err(|isolated_error| combined(display_error, &isolated_error)),
            }
        }
    }
}

fn select(
    request: &LaunchRequest,
    backend: BackendResult<&dyn Backend>,
    mode: BackendMode,
    reason: &str,
) -> BackendResult<LaunchSelection> {
    let backend = backend?;
    if backend.mode() != mode {
        return Err(unavailable(mode));
    }
    backend.launch_ready()?;
    let profile = backend.assess_launch(request)?;
    let strict = match request.strictness {
        Strictness::BestEffort => true,
        Strictness::Windows => profile.containment != Containment::BestEffort,
        Strictness::Full => profile.containment == Containment::Full,
    };
    if !strict {
        return Err(BackendError::new("required containment is unavailable").needs("containment"));
    }
    if request.inaudible && profile.audio != Audio::Silent {
        return Err(BackendError::new("inaudible launch is unavailable").needs("inaudible"));
    }
    if request.measure_audio && !profile.audio_measurement {
        return Err(BackendError::new("audio measurement is unavailable").needs("audio"));
    }
    Ok(LaunchSelection {
        mode,
        reason: reason.into(),
        profile,
    })
}

fn unavailable(mode: BackendMode) -> BackendError {
    BackendError::new(format!("{mode} mode is unavailable")).needs(mode.as_str())
}

fn combined(display: BackendError, isolated: &BackendError) -> BackendError {
    // An available backend can explain which explicit launch requirement it
    // could not honor, even when the other backend could not assess the request.
    let explicit_requirement = |failure: &BackendError| {
        matches!(
            failure
                .details
                .get("needs")
                .and_then(|value| value.as_str()),
            Some("containment" | "inaudible" | "audio")
        )
    };
    let mut failure = if !explicit_requirement(&display) && explicit_requirement(isolated) {
        isolated.clone()
    } else {
        display.clone()
    };
    failure.error = format!(
        "Hidden display: {}. Isolated desktop: {}",
        display.error, isolated.error
    );
    failure
}
