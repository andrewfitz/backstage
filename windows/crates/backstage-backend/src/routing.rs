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
    if request.display.is_some() && request.mode == RequestedMode::Isolated {
        return Err(BackendError::new("--display requires display mode").needs("display"));
    }
    match request.mode {
        RequestedMode::Display => select(
            request,
            display,
            BackendMode::Display,
            "display mode requested",
        ),
        RequestedMode::Isolated => select(
            request,
            isolated,
            BackendMode::Isolated,
            "isolated mode requested",
        ),
        RequestedMode::Automatic if request.display.is_some() => select(
            request,
            display,
            BackendMode::Display,
            "--display requires display mode",
        ),
        RequestedMode::Automatic if request.strictness != Strictness::BestEffort => select(
            request,
            isolated,
            BackendMode::Isolated,
            "strict containment requested",
        )
        .or_else(|isolated_error| {
            select(
                request,
                display,
                BackendMode::Display,
                &isolated_error.error,
            )
            .map_err(|display_error| combined(display_error, &isolated_error))
        }),
        RequestedMode::Automatic => {
            let display_selection = select(
                request,
                display,
                BackendMode::Display,
                "hidden display available",
            );
            match display_selection {
                Ok(selection) if !selection.profile.requires_real_input => Ok(selection),
                Ok(selection) => select(
                    request,
                    isolated,
                    BackendMode::Isolated,
                    "application needs real input",
                )
                .or(Ok(selection)),
                Err(display_error) => select(
                    request,
                    isolated,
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
    backend: Option<&dyn Backend>,
    mode: BackendMode,
    reason: &str,
) -> BackendResult<LaunchSelection> {
    let backend = backend
        .filter(|backend| backend.mode() == mode)
        .ok_or_else(|| unavailable(mode, None))?;
    let health = backend.health();
    if !health.available || health.suspended {
        return Err(unavailable(mode, health.reason));
    }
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

fn unavailable(mode: BackendMode, reason: Option<String>) -> BackendError {
    let name = match mode {
        BackendMode::Display => "display",
        BackendMode::Isolated => "isolated",
    };
    BackendError::new(reason.unwrap_or_else(|| format!("{name} mode is unavailable"))).needs(name)
}

fn combined(mut display: BackendError, isolated: &BackendError) -> BackendError {
    display.error = format!("{}. {}", display.error, isolated.error);
    display
}
