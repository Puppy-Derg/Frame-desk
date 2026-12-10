use std::ffi::CString;
use std::marker::PhantomData;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

use openvr_sys_bindings as sys;
use thiserror::Error;

pub const APP_KEY: &str = "frame-desk.steamvr";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplicationType {
    Overlay,
    Background,
    Utility,
}

impl ApplicationType {
    fn as_raw(self) -> sys::EVRApplicationType {
        match self {
            Self::Overlay => sys::EVRApplicationType_VRApplication_Overlay,
            Self::Background => sys::EVRApplicationType_VRApplication_Background,
            Self::Utility => sys::EVRApplicationType_VRApplication_Utility,
        }
    }
}

#[derive(Debug)]
pub struct Context {
    _main_thread_only: PhantomData<*const ()>,
}

impl Context {
    pub fn init(application_type: ApplicationType) -> Result<Self, OpenVrError> {
        let mut error = sys::EVRInitError_VRInitError_None;
        unsafe {
            sys::VR_InitInternal(&mut error, application_type.as_raw());
        }
        if error != sys::EVRInitError_VRInitError_None {
            return Err(OpenVrError::Init(error));
        }
        Ok(Self {
            _main_thread_only: PhantomData,
        })
    }

    pub fn register_application(
        &self,
        manifest: &Path,
        auto_launch: bool,
    ) -> Result<(), OpenVrError> {
        let applications = unsafe {
            self.interface::<sys::VR_IVRApplications_FnTable>(sys::IVRApplications_Version)?
        };
        let manifest = path_cstring(manifest)?;
        let app_key = CString::new(APP_KEY).expect("application key has no NUL bytes");
        let error = unsafe {
            required(
                applications.AddApplicationManifest,
                "AddApplicationManifest",
            )?(manifest.as_ptr().cast_mut(), false)
        };
        check_application(error)?;
        let error = unsafe {
            required(
                applications.SetApplicationAutoLaunch,
                "SetApplicationAutoLaunch",
            )?(app_key.as_ptr().cast_mut(), auto_launch)
        };
        check_application(error)
    }

    pub fn identify_application(&self) -> Result<(), OpenVrError> {
        let applications = unsafe {
            self.interface::<sys::VR_IVRApplications_FnTable>(sys::IVRApplications_Version)?
        };
        let app_key = CString::new(APP_KEY).expect("application key has no NUL bytes");
        let error = unsafe {
            required(applications.IdentifyApplication, "IdentifyApplication")?(
                std::process::id(),
                app_key.as_ptr().cast_mut(),
            )
        };
        check_application(error)
    }

    pub fn create_dashboard_overlay(&self) -> Result<DashboardOverlay, OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let key = CString::new(APP_KEY).expect("application key has no NUL bytes");
        let name = CString::new("Frame Desk").expect("overlay name has no NUL bytes");
        let mut main = 0;
        let mut thumbnail = 0;
        let error = unsafe {
            required(overlays.CreateDashboardOverlay, "CreateDashboardOverlay")?(
                key.as_ptr().cast_mut(),
                name.as_ptr().cast_mut(),
                &mut main,
                &mut thumbnail,
            )
        };
        check_overlay(error)?;
        Ok(DashboardOverlay { main, thumbnail })
    }

    pub fn set_overlay_image(&self, overlay: u64, path: &Path) -> Result<(), OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let path = path_cstring(path)?;
        let error = unsafe {
            required(overlays.SetOverlayFromFile, "SetOverlayFromFile")?(
                overlay,
                path.as_ptr().cast_mut(),
            )
        };
        check_overlay(error)
    }

    pub fn set_overlay_rgba(
        &self,
        overlay: u64,
        pixels: &mut [u8],
        width: u32,
        height: u32,
    ) -> Result<(), OpenVrError> {
        let expected = width as usize * height as usize * 4;
        if pixels.len() != expected {
            return Err(OpenVrError::InvalidPixelBuffer {
                expected,
                actual: pixels.len(),
            });
        }
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let error = unsafe {
            required(overlays.SetOverlayRaw, "SetOverlayRaw")?(
                overlay,
                pixels.as_mut_ptr().cast(),
                width,
                height,
                4,
            )
        };
        check_overlay(error)
    }

    pub fn set_overlay_width(&self, overlay: u64, meters: f32) -> Result<(), OpenVrError> {
        if !meters.is_finite() || meters <= 0.0 {
            return Err(OpenVrError::InvalidOverlayWidth);
        }
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let error = unsafe {
            required(overlays.SetOverlayWidthInMeters, "SetOverlayWidthInMeters")?(overlay, meters)
        };
        check_overlay(error)
    }

    pub fn create_overlay(&self, key: &str, name: &str) -> Result<u64, OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let key = CString::new(key)?;
        let name = CString::new(name)?;
        let mut handle = 0;
        let error = unsafe {
            required(overlays.CreateOverlay, "CreateOverlay")?(
                key.as_ptr().cast_mut(),
                name.as_ptr().cast_mut(),
                &mut handle,
            )
        };
        check_overlay(error)?;
        Ok(handle)
    }

    pub fn set_overlay_visibility(&self, overlay: u64, visible: bool) -> Result<(), OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let error = unsafe {
            if visible {
                required(overlays.ShowOverlay, "ShowOverlay")?(overlay)
            } else {
                required(overlays.HideOverlay, "HideOverlay")?(overlay)
            }
        };
        check_overlay(error)
    }

    pub fn set_overlay_transform_absolute(
        &self,
        overlay: u64,
        transform: Matrix34,
    ) -> Result<(), OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let mut transform = raw_matrix(transform);
        let error = unsafe {
            required(
                overlays.SetOverlayTransformAbsolute,
                "SetOverlayTransformAbsolute",
            )?(
                overlay,
                sys::ETrackingUniverseOrigin_TrackingUniverseStanding,
                &mut transform,
            )
        };
        check_overlay(error)
    }

    pub fn set_overlay_transform_relative(
        &self,
        overlay: u64,
        device: u32,
        transform: Matrix34,
    ) -> Result<(), OpenVrError> {
        let overlays =
            unsafe { self.interface::<sys::VR_IVROverlay_FnTable>(sys::IVROverlay_Version)? };
        let mut transform = raw_matrix(transform);
        let error = unsafe {
            required(
                overlays.SetOverlayTransformTrackedDeviceRelative,
                "SetOverlayTransformTrackedDeviceRelative",
            )?(overlay, device, &mut transform)
        };
        check_overlay(error)
    }

    pub fn controller_index(&self, hand: Hand) -> Result<Option<u32>, OpenVrError> {
        let system =
            unsafe { self.interface::<sys::VR_IVRSystem_FnTable>(sys::IVRSystem_Version)? };
        let role = match hand {
            Hand::Left => sys::ETrackedControllerRole_TrackedControllerRole_LeftHand,
            Hand::Right => sys::ETrackedControllerRole_TrackedControllerRole_RightHand,
        };
        let index = unsafe {
            required(
                system.GetTrackedDeviceIndexForControllerRole,
                "GetTrackedDeviceIndexForControllerRole",
            )?(role)
        };
        if index == sys::k_unTrackedDeviceIndexInvalid as u32
            || index >= sys::k_unMaxTrackedDeviceCount as u32
        {
            return Ok(None);
        }
        let class =
            unsafe { required(system.GetTrackedDeviceClass, "GetTrackedDeviceClass")?(index) };
        if class == sys::ETrackedDeviceClass_TrackedDeviceClass_Controller {
            Ok(Some(index))
        } else {
            Ok(None)
        }
    }

    pub fn device_pose(&self, device: u32) -> Result<Option<Matrix34>, OpenVrError> {
        if device >= sys::k_unMaxTrackedDeviceCount as u32 {
            return Ok(None);
        }
        let system =
            unsafe { self.interface::<sys::VR_IVRSystem_FnTable>(sys::IVRSystem_Version)? };
        let mut poses = unsafe {
            std::mem::zeroed::<[sys::TrackedDevicePose_t; sys::k_unMaxTrackedDeviceCount as usize]>(
            )
        };
        unsafe {
            required(
                system.GetDeviceToAbsoluteTrackingPose,
                "GetDeviceToAbsoluteTrackingPose",
            )?(
                sys::ETrackingUniverseOrigin_TrackingUniverseStanding,
                0.0,
                poses.as_mut_ptr(),
                poses.len() as u32,
            );
        }
        let pose = poses[device as usize];
        Ok(pose
            .bPoseIsValid
            .then_some(pose.mDeviceToAbsoluteTracking.m))
    }

    pub fn button_pressed(&self, device: u32, button: Button) -> Result<bool, OpenVrError> {
        let system =
            unsafe { self.interface::<sys::VR_IVRSystem_FnTable>(sys::IVRSystem_Version)? };
        let mut state = unsafe { std::mem::zeroed::<sys::VRControllerState_t>() };
        let valid = unsafe {
            required(system.GetControllerState, "GetControllerState")?(
                device,
                &mut state,
                std::mem::size_of::<sys::VRControllerState_t>() as u32,
            )
        };
        if !valid {
            return Ok(false);
        }
        let button = match button {
            Button::A => sys::EVRButtonId_k_EButton_A,
            Button::Grip => sys::EVRButtonId_k_EButton_Grip,
        };
        Ok(state.ulButtonPressed & (1_u64 << button) != 0)
    }

    pub fn should_quit(&self) -> Result<bool, OpenVrError> {
        let system =
            unsafe { self.interface::<sys::VR_IVRSystem_FnTable>(sys::IVRSystem_Version)? };
        loop {
            let mut event = unsafe { std::mem::zeroed::<sys::VREvent_t>() };
            let available = unsafe {
                required(system.PollNextEvent, "PollNextEvent")?(
                    &mut event,
                    std::mem::size_of::<sys::VREvent_t>() as u32,
                )
            };
            if !available {
                return Ok(false);
            }
            if matches!(
                event.eventType as i32,
                sys::EVREventType_VREvent_Quit
                    | sys::EVREventType_VREvent_ProcessQuit
                    | sys::EVREventType_VREvent_DriverRequestedQuit
            ) {
                return Ok(true);
            }
        }
    }

    unsafe fn interface<T>(&self, version: &[u8]) -> Result<&T, OpenVrError> {
        let mut name = b"FnTable:".to_vec();
        name.extend_from_slice(version);
        let mut error = sys::EVRInitError_VRInitError_None;
        let pointer = unsafe { sys::VR_GetGenericInterface(name.as_ptr().cast(), &mut error) };
        if error != sys::EVRInitError_VRInitError_None {
            return Err(OpenVrError::Init(error));
        }
        if pointer == 0 {
            return Err(OpenVrError::NullInterface);
        }
        Ok(unsafe { &*(pointer as *const T) })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        unsafe { sys::VR_ShutdownInternal() }
    }
}

pub type Matrix34 = [[f32; 4]; 3];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hand {
    Left,
    Right,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    A,
    Grip,
}

fn raw_matrix(matrix: Matrix34) -> sys::HmdMatrix34_t {
    sys::HmdMatrix34_t { m: matrix }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DashboardOverlay {
    pub main: u64,
    pub thumbnail: u64,
}

pub fn application_manifest(binary_path: &Path, arguments: &str) -> serde_json::Value {
    let binary_path = binary_path.to_string_lossy();
    serde_json::json!({
        "source": "builtin",
        "applications": [{
            "app_key": APP_KEY,
            "launch_type": "binary",
            "binary_path_linux": binary_path,
            "arguments": arguments,
            "is_dashboard_overlay": true,
            "strings": {
                "en_us": {
                    "name": "Frame Desk",
                    "description": "Wayland desktop streaming and Steam Frame statistics"
                }
            }
        }]
    })
}

fn path_cstring(path: &Path) -> Result<CString, OpenVrError> {
    Ok(CString::new(path.as_os_str().as_bytes())?)
}

unsafe fn required<T>(function: Option<T>, name: &'static str) -> Result<T, OpenVrError> {
    function.ok_or(OpenVrError::MissingFunction(name))
}

fn check_application(error: sys::EVRApplicationError) -> Result<(), OpenVrError> {
    if error == sys::EVRApplicationError_VRApplicationError_None {
        Ok(())
    } else {
        Err(OpenVrError::Application(error))
    }
}

fn check_overlay(error: sys::EVROverlayError) -> Result<(), OpenVrError> {
    if error == sys::EVROverlayError_VROverlayError_None {
        Ok(())
    } else {
        Err(OpenVrError::Overlay(error))
    }
}

#[derive(Debug, Error)]
pub enum OpenVrError {
    #[error("OpenVR initialization failed with error {0}")]
    Init(i32),
    #[error("OpenVR application call failed with error {0}")]
    Application(i32),
    #[error("OpenVR overlay call failed with error {0}")]
    Overlay(i32),
    #[error("OpenVR returned a null interface")]
    NullInterface,
    #[error("OpenVR function {0} is unavailable")]
    MissingFunction(&'static str),
    #[error("path contains an embedded NUL byte")]
    InvalidPath(#[from] std::ffi::NulError),
    #[error("pixel buffer has {actual} bytes; expected {expected}")]
    InvalidPixelBuffer { expected: usize, actual: usize },
    #[error("overlay width must be a positive finite number")]
    InvalidOverlayWidth,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_is_an_auto_launchable_dashboard_application() {
        let manifest = application_manifest(Path::new("/usr/bin/frame-desk-steamvr"), "run");
        let application = &manifest["applications"][0];
        assert_eq!(application["app_key"], APP_KEY);
        assert_eq!(application["is_dashboard_overlay"], true);
        assert_eq!(
            application["binary_path_linux"],
            "/usr/bin/frame-desk-steamvr"
        );
        assert_eq!(application["arguments"], "run");
    }
}
