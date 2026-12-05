// Job Object do Windows: todo processo do motor entra num job com `KILL_ON_JOB_CLOSE`. Se o app
// for morto (kill, queda), o Windows fecha o handle e mata o python.exe junto, sem órfãos.

#[cfg(windows)]
mod imp {
    use std::{ffi::c_void, os::windows::io::RawHandle};

    use windows_sys::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation, SetInformationJobObject,
            JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        },
    };

    pub struct Job(HANDLE);

    // SAFETY: o handle de um job é só um número do kernel; as chamadas sobre ele são thread-safe.
    unsafe impl Send for Job {}
    unsafe impl Sync for Job {}

    impl Job {
        /// Cria o job; `None` se o Windows recusar (o motor segue sem a proteção).
        pub fn new() -> Option<Job> {
            // SAFETY: chamadas Win32 com ponteiros nulos permitidos e uma struct zerada do tamanho certo.
            unsafe {
                let handle = CreateJobObjectW(std::ptr::null(), std::ptr::null());
                if handle.is_null() {
                    return None;
                }
                let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
                info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
                let ok = SetInformationJobObject(
                    handle,
                    JobObjectExtendedLimitInformation,
                    std::ptr::from_ref(&info).cast::<c_void>(),
                    std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
                );
                if ok == 0 {
                    CloseHandle(handle);
                    return None;
                }
                Some(Job(handle))
            }
        }

        /// Põe o processo no job. `false` se o Windows recusou.
        pub fn assign(&self, process: RawHandle) -> bool {
            // SAFETY: `process` é o handle de um processo vivo, emprestado do `Child`.
            unsafe { AssignProcessToJobObject(self.0, process as HANDLE) != 0 }
        }
    }

    impl Drop for Job {
        fn drop(&mut self) {
            // SAFETY: o handle é nosso e só é fechado aqui.
            unsafe { CloseHandle(self.0) };
        }
    }
}

#[cfg(windows)]
pub use imp::Job;

#[cfg(not(windows))]
pub struct Job;

#[cfg(not(windows))]
impl Job {
    pub fn new() -> Option<Job> {
        None
    }
}

#[cfg(all(test, windows))]
mod tests {
    use std::{os::windows::io::AsRawHandle, process::Command, time::{Duration, Instant}};

    use super::*;

    #[test]
    fn processo_do_job_morre_quando_o_handle_fecha() {
        let job = Job::new().expect("job criado");
        let mut child = Command::new("ping").args(["-n", "60", "127.0.0.1"]).stdout(std::process::Stdio::null()).spawn().unwrap();
        assert!(job.assign(child.as_raw_handle()));
        assert!(child.try_wait().unwrap().is_none(), "o processo está vivo com o job aberto");
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(5);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                panic!("o processo continuou vivo depois de fechar o job");
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}
