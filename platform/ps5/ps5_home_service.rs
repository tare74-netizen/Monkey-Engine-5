// SPDX-License-Identifier: GPL-3.0-or-later
//! OS-managed applications. Installed presence does not prove a visible
//! shell tile or provide a filesystem attachment for an archive.
use super::{accepted, monkey_ps5_register_title_dir, monkey_ps5_request_standard_launch,
    title_bytes, validate_title_dir, ApplicationId, HomeService, InstallationRequestError,
    LaunchRequestError};
use monkey_engine_core::application_runtime::InstallationEvidence;
use std::{io, path::{Path, PathBuf}};

#[derive(Default)]
pub struct Ps5HomeService {
    directory: Option<(ApplicationId, PathBuf)>,
}

impl Ps5HomeService {
    pub fn resolve(id: &ApplicationId) -> io::Result<Option<ApplicationId>> {
        title_bytes(id)?;
        match crate::native_observe::installation_evidence(id.as_str())? {
            InstallationEvidence::NotInstallingPresent => Ok(Some(id.clone())),
            InstallationEvidence::NotInstallingAbsent => Ok(None),
            InstallationEvidence::Installing { .. } | InstallationEvidence::Unknown =>
                Err(io::Error::new(io::ErrorKind::WouldBlock, "installation state unresolved")),
        }
    }

    pub fn for_directory(folder: &Path, id: &ApplicationId) -> io::Result<Self> {
        validate_title_dir(folder, id.as_str())?;
        Ok(Self { directory: Some((id.clone(), folder.to_owned())) })
    }

    // Consume the selected source once. The install journal needs the
    // distinction between accepted, pending and uncertain submissions.
    pub(super) fn submit_directory(&mut self, id: &ApplicationId) -> Result<bool, InstallationRequestError> {
        let (_, folder) = self.directory.take().filter(|(expected, _)| expected == id)
            .ok_or_else(|| InstallationRequestError::Rejected(io::Error::new(
                io::ErrorKind::InvalidInput, "no matching directory selected")))?;
        if !super::title_dir_available() {
            return Err(InstallationRequestError::Rejected(io::Error::new(
                io::ErrorKind::Unsupported, "directory registration unavailable")));
        }
        let parent = super::validate_directory(&folder, id.as_str(), true).map_err(InstallationRequestError::Rejected)?;
        let bytes=title_bytes(id).map_err(InstallationRequestError::Rejected)?;
        let mut attempted=0;
        // SAFETY: bounded live NUL-terminated inputs and writable output for a synchronous call.
        let rc=unsafe{monkey_ps5_register_title_dir(parent.as_ptr(),bytes.as_ptr(),10,&mut attempted)};
        match (attempted,rc){
            (1,0)=>Ok(true),(1,1)=>Ok(false),
            (0,_)=>Err(InstallationRequestError::Rejected(io::Error::other(format!("directory registration refused ({rc})")))),
            _=>Err(InstallationRequestError::Uncertain(io::Error::other(format!("directory registration unconfirmed ({rc})")))),
        }
    }

    pub(super) fn launch_installed(title: &ApplicationId) -> Result<(), LaunchRequestError> {
        match Self::resolve(title).map_err(LaunchRequestError::Rejected)? {
            Some(_) => (),
            None => return Err(LaunchRequestError::Rejected(io::Error::new(
                io::ErrorKind::NotFound, "application is not installed"))),
        }
        let id=title_bytes(title).map_err(LaunchRequestError::Rejected)?;
        let mut attempted=0i32;
        // SAFETY: fixed initialized NUL-terminated input and writable scalar.
        // Default OS launch may replace the process.
        let rc=unsafe{monkey_ps5_request_standard_launch(id.as_ptr(),10,&mut attempted)};
        accepted(rc).map_err(|e|if attempted==0{LaunchRequestError::Rejected(e)}else{LaunchRequestError::Uncertain(e)})
    }
}

impl HomeService for Ps5HomeService {
    fn available(&self) -> bool { true }

    fn is_registered(&mut self, id: &ApplicationId) -> io::Result<bool> {
        Ok(Self::resolve(id)?.is_some())
    }

    fn register(&mut self, id: &ApplicationId) -> io::Result<()> {
        match self.submit_directory(id) {
            Ok(true) => Ok(()),
            Ok(false) => Err(io::Error::new(io::ErrorKind::WouldBlock, "registration pending")),
            Err(InstallationRequestError::Rejected(e) | InstallationRequestError::Uncertain(e)) => Err(e),
        }
    }

    fn unregister(&mut self, _: &ApplicationId) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "OS-managed installation cannot be detached"))
    }

    fn request_launch(&mut self, id: &ApplicationId) -> io::Result<()> {
        // Only a definite rejection can release the lifecycle guard.
        match Self::launch_installed(id) {
            Ok(()) | Err(LaunchRequestError::Uncertain(_)) => Ok(()),
            Err(LaunchRequestError::Rejected(e)) => Err(e),
        }
    }
}
