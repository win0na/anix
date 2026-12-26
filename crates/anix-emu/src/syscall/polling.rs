//! Polling over guest descriptors: `ppoll`.
//!
//! aarch64 has no `poll` syscall; libc implements `poll(2)` on top of
//! `ppoll`, so that is the one translated here.
//!
//! The runtime never blocks a host thread: when another guest context can
//! run, an infinite `ppoll` parks the calling guest thread until a watched
//! descriptor becomes ready (or a peer closes). With no other runnable
//! context, or for finite timeouts, it reports the readiness it can see and
//! returns `0` immediately when nothing is ready. Regular files are always
//! ready; the terminal, pipes, and sockets report what is buffered; audio
//! devices require both the matching open access mode and host readiness.

use crate::event::EPOLLRDHUP;
use crate::host::Host;
use crate::process::{FileDescriptor, Pid, PollWait, Process};

use super::{errno, lock_file, Kernel};

/// `POLLIN`.
pub const POLLIN: i16 = 0x1;
/// `POLLOUT`.
pub const POLLOUT: i16 = 0x4;
/// `POLLERR`.
pub const POLLERR: i16 = 0x8;
/// `POLLHUP`.
pub const POLLHUP: i16 = 0x10;
/// `POLLNVAL`.
pub const POLLNVAL: i16 = 0x20;

/// Most descriptors one `ppoll` call may watch.
pub const MAX_POLL_FDS: u64 = 1024;

/// Size of one guest `struct pollfd`.
const POLLFD_SIZE: u64 = 8;

impl<H: Host> Kernel<H> {
    /// `ppoll(fds, nfds, timeout, sigmask, sigsetsize)`.
    pub(super) fn sys_ppoll(
        &mut self,
        process: &mut Process,
        fds: u64,
        nfds: u64,
        timeout: u64,
        sigmask: u64,
        sigsetsize: u64,
    ) -> i64 {
        if nfds > MAX_POLL_FDS {
            return -(errno::EINVAL) as i64;
        }
        let infinite = timeout == 0;
        if !infinite {
            if let Err(errno) = super::tasks::read_timespec(process, timeout) {
                return -(errno) as i64;
            }
        }
        if sigmask != 0 {
            if sigsetsize != super::signals::KERNEL_SIGSET_SIZE {
                return -(errno::EINVAL) as i64;
            }
            let mut mask = [0u8; 8];
            if process.memory.read(sigmask, &mut mask).is_err() {
                return -(errno::EFAULT) as i64;
            }
            // The temporary mask is not applied: the runtime never delivers
            // signals, so there is nothing for it to affect.
        }
        let ready = match self.poll_results(process, fds, nfds) {
            Ok(ready) => ready,
            Err(errno) => return -(errno as i64),
        };
        if ready == 0 && infinite && (process.in_table() || self.has_runnable_table()) {
            let thread = process.current_thread_mut();
            thread.poll_wait = Some(PollWait { fds_addr: fds, nfds });
            thread.blocked = true;
            self.poll_waiters += 1;
            self.poll_check_countdown = 1;
        }
        ready as i64
    }

    /// Evaluates a `pollfd` array, writes its `revents`, and returns the count
    /// of descriptors with events.
    fn poll_results(&mut self, process: &mut Process, fds: u64, nfds: u64) -> Result<i32, i32> {
        let mut ready = 0;
        for index in 0..nfds {
            let Some(at) = index
                .checked_mul(POLLFD_SIZE)
                .and_then(|offset| fds.checked_add(offset))
            else {
                return Err(errno::EFAULT);
            };
            let mut entry = [0u8; POLLFD_SIZE as usize];
            if process.memory.read(at, &mut entry).is_err() {
                return Err(errno::EFAULT);
            }
            let fd = i32::from_le_bytes(entry[0..4].try_into().expect("4 bytes"));
            let events = i16::from_le_bytes([entry[4], entry[5]]);
            let revents = self.poll_events(process, fd, events);
            if revents != 0 {
                ready += 1;
            }
            if process
                .memory
                .write(at + 6, &revents.to_le_bytes())
                .is_err()
            {
                return Err(errno::EFAULT);
            }
        }
        Ok(ready)
    }

    /// Wakes threads whose blocking `ppoll` now has a ready descriptor.
    pub(crate) fn try_complete_poll_waits(&mut self, process: &mut Process) {
        if process.is_exited() {
            let count = process
                .threads()
                .iter()
                .filter(|thread| thread.poll_wait.is_some())
                .count();
            for thread in process.threads_mut() {
                thread.poll_wait = None;
                thread.blocked = false;
            }
            self.poll_waiters = self.poll_waiters.saturating_sub(count);
            return;
        }
        let thread_count = process.threads().len();
        for index in 0..thread_count {
            let Some(wait) = process.threads()[index].poll_wait else {
                continue;
            };
            let result = self.poll_results(process, wait.fds_addr, wait.nfds);
            let complete = match &result {
                Ok(count) => *count > 0,
                Err(_) => true,
            };
            if !complete {
                continue;
            }
            let value = match result {
                Ok(count) => count as i64,
                Err(errno) => -(errno as i64),
            };
            let thread = &mut process.threads_mut()[index];
            thread.poll_wait = None;
            thread.blocked = false;
            thread.cpu.x[0] = value as u64;
            self.poll_waiters = self.poll_waiters.saturating_sub(1);
        }
    }

    /// Wakes threads whose blocking `read` can now make progress.
    pub(crate) fn try_complete_read_waits(&mut self, process: &mut Process) {
        if process.is_exited() {
            let count = process
                .threads()
                .iter()
                .filter(|thread| thread.read_wait.is_some())
                .count();
            for thread in process.threads_mut() {
                thread.read_wait = None;
                thread.blocked = false;
            }
            self.read_waiters = self.read_waiters.saturating_sub(count);
            return;
        }
        let thread_count = process.threads().len();
        for index in 0..thread_count {
            let Some(wait) = process.threads()[index].read_wait else {
                continue;
            };
            let mut data = vec![0u8; wait.count as usize];
            let value = match self.read_fd_bytes(process, wait.fd, &mut data) {
                Ok(read) => {
                    if process.memory.write(wait.buffer, &data[..read]).is_err() {
                        -(errno::EFAULT) as i64
                    } else {
                        read as i64
                    }
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => continue,
                Err(err) => -(super::io_errno(&err)) as i64,
            };
            let thread = &mut process.threads_mut()[index];
            thread.read_wait = None;
            thread.blocked = false;
            thread.cpu.x[0] = value as u64;
            self.read_waiters = self.read_waiters.saturating_sub(1);
        }
    }

    /// Wakes blocked `read` waiters in the process table.
    pub(crate) fn try_complete_table_reads(&mut self) {
        if self.read_waiters == 0 {
            return;
        }
        let pids: Vec<Pid> = self
            .processes
            .iter()
            .filter(|(_, process)| process.has_read_waiters())
            .map(|(pid, _)| pid)
            .collect();
        for pid in pids {
            if let Some(mut process) = self.processes.remove(pid) {
                self.try_complete_read_waits(&mut process);
                self.processes.insert(pid, process);
            }
        }
    }

    /// Wakes blocked `ppoll` waiters in the process table.
    pub(crate) fn try_complete_table_polls(&mut self) {
        if self.poll_waiters == 0 {
            return;
        }
        let pids: Vec<Pid> = self
            .processes
            .iter()
            .filter(|(_, process)| process.has_poll_waiters())
            .map(|(pid, _)| pid)
            .collect();
        for pid in pids {
            if let Some(mut process) = self.processes.remove(pid) {
                self.try_complete_poll_waits(&mut process);
                self.processes.insert(pid, process);
            }
        }
    }

    /// Readiness of one descriptor, filtered to the requested events.
    fn poll_events(&mut self, process: &mut Process, fd: i32, events: i16) -> i16 {
        if fd < 0 {
            return 0;
        }
        let Some(descriptor) = process.fds.get(fd) else {
            return POLLNVAL;
        };
        let revents = descriptor_ready(&mut self.host, descriptor) as i16;
        (revents & events) | (revents & (POLLERR | POLLHUP | POLLNVAL))
    }
}

/// Readiness bits for one open descriptor, using the shared `EPOLL*`/`POLL*`
/// numeric layout. `POLLIN`, `POLLOUT`, `POLLERR` and `POLLHUP` have the same
/// values in both interfaces.
pub(super) fn descriptor_ready<H: Host>(host: &mut H, descriptor: &FileDescriptor) -> u32 {
    let mut ready = 0u32;
    match descriptor {
        FileDescriptor::Stdin => {
            if host.input_pending() > 0 {
                ready |= POLLIN as u32;
            }
        }
        FileDescriptor::Stdout | FileDescriptor::Stderr => ready |= POLLOUT as u32,
        // Regular files never block; synthetic devices report buffered data.
        FileDescriptor::File(file) => {
            let guard = lock_file(file);
            if guard.is_audio_device() {
                let readable = guard.readable();
                let writable = guard.writable();
                drop(guard);
                if readable && host.read_audio_ready() {
                    ready |= POLLIN as u32;
                }
                if writable && host.write_audio_ready() {
                    ready |= POLLOUT as u32;
                }
            } else if let Some((readable, writable, hangup, error)) = guard.device_readiness() {
                if readable {
                    ready |= POLLIN as u32;
                }
                if writable {
                    ready |= POLLOUT as u32;
                }
                if hangup {
                    ready |= POLLHUP as u32;
                }
                if error {
                    ready |= POLLERR as u32;
                }
            } else {
                ready |= (POLLIN | POLLOUT) as u32;
            }
        }
        FileDescriptor::PipeRead(end) => {
            if end.is_readable() {
                ready |= POLLIN as u32;
            }
            if end.peer_closed() {
                ready |= POLLHUP as u32;
            }
        }
        FileDescriptor::PipeWrite(end) => {
            if end.is_writable() {
                ready |= POLLOUT as u32;
            }
            if end.peer_closed() {
                ready |= POLLERR as u32;
            }
        }
        FileDescriptor::Socket(socket) => {
            if socket.poll_readable() {
                ready |= POLLIN as u32;
            }
            if socket.poll_writable() {
                ready |= POLLOUT as u32;
            }
        }
        FileDescriptor::Unix(socket) => {
            if socket.poll_readable() {
                ready |= POLLIN as u32;
            }
            if socket.poll_writable() {
                ready |= POLLOUT as u32;
            }
            if socket.peer_shutdown_write() {
                ready |= EPOLLRDHUP;
            }
            if socket.peer_closed() {
                ready |= POLLHUP as u32;
            }
        }
        FileDescriptor::EventFd(event) => {
            if event.readable() {
                ready |= POLLIN as u32;
            }
            if event.writable() {
                ready |= POLLOUT as u32;
            }
        }
        FileDescriptor::TimerFd(timer) => {
            if timer.readable() {
                ready |= POLLIN as u32;
            }
        }
        // An epoll descriptor cannot be watched by another epoll instance;
        // direct poll support is not part of the runtime's subset.
        FileDescriptor::Epoll(_) => {}
    }
    ready
}

#[cfg(test)]
mod tests {
    use super::super::nr;
    use super::super::test_support::{call, setup, write_path};
    use super::super::{AT_FDCWD, DispatchOutcome};
    use crate::host::{
        Audio, Clipboard, HeadlessHost, Notifications, TerminalInput, TerminalOutput,
    };
    use crate::memory::{AddressSpace, Permissions, PAGE_SIZE};
    use crate::pipe::PipeEnd;
    use crate::test_image::TempDir;
    use crate::vfs::Vfs;
    use super::*;

    struct SilentAudioHost;

    impl TerminalOutput for SilentAudioHost {
        fn write_stdout(&mut self, _bytes: &[u8]) -> std::io::Result<()> {
            Ok(())
        }

        fn write_stderr(&mut self, _bytes: &[u8]) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl TerminalInput for SilentAudioHost {
        fn read_input(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
            Ok(0)
        }
    }

    impl Clipboard for SilentAudioHost {
        fn read_clipboard(&mut self) -> std::io::Result<String> {
            Ok(String::new())
        }

        fn write_clipboard(&mut self, _text: &str) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Notifications for SilentAudioHost {
        fn notify(&mut self, _title: &str, _body: &str) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl Audio for SilentAudioHost {
        fn play_audio(&mut self, _samples: &[i16]) -> std::io::Result<()> {
            Ok(())
        }
    }

    fn invoke<H: Host>(
        kernel: &mut Kernel<H>,
        process: &mut Process,
        number: u64,
        args: [u64; 6],
    ) -> i64 {
        {
            let cpu = &mut process.current_thread_mut().cpu;
            cpu.x[8] = number;
            cpu.x[..6].copy_from_slice(&args);
        }
        assert_eq!(kernel.dispatch(process), DispatchOutcome::Continue);
        process.current_thread().cpu.x[0] as i64
    }

    fn silent_setup(tag: &str) -> (TempDir, Kernel<SilentAudioHost>, Process) {
        let temp = TempDir::new(tag);
        let root = temp.path().join("root");
        std::fs::create_dir_all(&root).unwrap();
        let kernel = Kernel::new(Vfs::new(&root).unwrap(), SilentAudioHost);
        let mut memory = AddressSpace::new();
        memory
            .map(0x1000, PAGE_SIZE * 4, Permissions::READ_WRITE)
            .unwrap();
        let process = Process::new(7, memory, 0x1000, 0x8000);
        (temp, kernel, process)
    }

    fn write_pollfd(process: &mut Process, at: u64, fd: i32, events: i16) {
        let mut entry = [0u8; 8];
        entry[0..4].copy_from_slice(&fd.to_le_bytes());
        entry[4..6].copy_from_slice(&events.to_le_bytes());
        process.memory.write(at, &entry).unwrap();
    }

    fn read_revents(process: &Process, at: u64) -> i16 {
        let mut entry = [0u8; 8];
        process.memory.read(at, &mut entry).unwrap();
        i16::from_le_bytes([entry[6], entry[7]])
    }

    #[test]
    fn standard_descriptors_report_readiness() {
        let (_temp, mut kernel, mut process) = setup("ppoll");
        write_pollfd(&mut process, 0x1000, 1, POLLOUT | POLLIN);
        write_pollfd(&mut process, 0x1008, 0, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 2, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1000), POLLOUT);
        assert_eq!(read_revents(&process, 0x1008), 0);

        // Input makes stdin readable.
        kernel.host.push_input(b"x");
        write_pollfd(&mut process, 0x1008, 0, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1008, 1, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1008), POLLIN);
    }

    #[test]
    fn audio_device_reports_read_and_write_readiness() {
        let (_temp, mut kernel, mut process) = setup("ppoll-audio");
        write_path(&mut process, 0x1100, "/dev/anix-audio");
        let fd = call(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1100, 2, 0, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");
        write_pollfd(&mut process, 0x1000, fd as i32, POLLIN | POLLOUT);
        // No capture queued yet: only playback accepts writes.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1000), POLLOUT);

        kernel.host.push_capture(&[0; 4]);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1000), POLLIN | POLLOUT);
        // Polling observes readiness without consuming queued capture.
        assert_eq!(kernel.host.capture.len(), 4);
    }

    #[test]
    fn audio_device_poll_respects_access_mode() {
        let (_temp, mut kernel, mut process) = setup("ppoll-audio-access");
        write_path(&mut process, 0x1100, "/dev/anix-audio");
        let open = |kernel: &mut Kernel<HeadlessHost>, process: &mut Process, flags: u64| {
            let fd = call(
                kernel,
                process,
                nr::OPENAT,
                [AT_FDCWD as u64, 0x1100, flags, 0, 0, 0],
            );
            assert!(fd >= 3, "unexpected fd {fd}");
            fd as i32
        };
        let read_write = open(&mut kernel, &mut process, 2);
        let read_only = open(&mut kernel, &mut process, 0);
        let write_only = open(&mut kernel, &mut process, 1);

        for (fd, expected) in [
            (read_write, POLLOUT),
            (read_only, 0),
            (write_only, POLLOUT),
        ] {
            write_pollfd(&mut process, 0x1000, fd, POLLIN | POLLOUT);
            let count = call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0],
            );
            assert_eq!(count, i64::from(expected != 0));
            assert_eq!(read_revents(&process, 0x1000), expected);
        }

        kernel.host.push_capture(&[1, 2, 3, 4]);
        for (fd, expected) in [
            (read_write, POLLIN | POLLOUT),
            (read_only, POLLIN),
            (write_only, POLLOUT),
        ] {
            write_pollfd(&mut process, 0x1000, fd, POLLIN | POLLOUT);
            assert_eq!(
                call(
                    &mut kernel,
                    &mut process,
                    nr::PPOLL,
                    [0x1000, 1, 0, 0, 0, 0]
                ),
                1
            );
            assert_eq!(read_revents(&process, 0x1000), expected);
        }
    }

    #[test]
    fn audio_device_poll_requires_host_readiness() {
        let (_temp, mut kernel, mut process) = silent_setup("ppoll-silent-audio");
        write_path(&mut process, 0x1100, "/dev/anix-audio");
        let fd = invoke(
            &mut kernel,
            &mut process,
            nr::OPENAT,
            [AT_FDCWD as u64, 0x1100, 2, 0, 0, 0],
        );
        assert!(fd >= 3, "unexpected fd {fd}");
        write_pollfd(&mut process, 0x1000, fd as i32, POLLIN | POLLOUT);
        assert_eq!(
            invoke(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            0
        );
        assert_eq!(read_revents(&process, 0x1000), 0);
    }

    #[test]
    fn invalid_descriptors_and_pointers_are_typed() {
        let (_temp, mut kernel, mut process) = setup("ppoll-invalid");
        write_pollfd(&mut process, 0x1000, 99, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1000), POLLNVAL);

        // Negative descriptors are ignored.
        write_pollfd(&mut process, 0x1000, -1, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            0
        );

        // Bad fd array, timeout and signal mask pointers.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0xDEAD_0000, 1, 0, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0xDEAD_0000, 0, 0, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0xDEAD_0000, 8, 0]
            ),
            -(errno::EFAULT) as i64
        );
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0x1000, 16, 0]
            ),
            -(errno::EINVAL) as i64
        );
        // Too many descriptors.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, MAX_POLL_FDS + 1, 0, 0, 0, 0]
            ),
            -(errno::EINVAL) as i64
        );
    }

    #[test]
    fn pipe_readiness_is_reported() {
        let (_temp, mut kernel, mut process) = setup("ppoll-pipe");
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PIPE2,
                [0x1100, 0, 0, 0, 0, 0]
            ),
            0
        );
        let read_fd = process.memory.read_u32(0x1100).unwrap() as i32;
        let write_fd = process.memory.read_u32(0x1104).unwrap() as i32;

        // An empty pipe with an open writer is neither readable nor hung up.
        write_pollfd(&mut process, 0x1000, read_fd, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            0
        );
        // A written byte makes it readable, and the write end writable.
        process.memory.write(0x1200, b"x").unwrap();
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::WRITE,
                [write_fd as u64, 0x1200, 1, 0, 0, 0]
            ),
            1
        );
        write_pollfd(&mut process, 0x1000, read_fd, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            1
        );
        assert_eq!(read_revents(&process, 0x1000), POLLIN);
        // Closing the writer leaves a hangup once the buffer drains.
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::CLOSE,
                [write_fd as u64, 0, 0, 0, 0, 0]
            ),
            0
        );
        write_pollfd(&mut process, 0x1000, read_fd, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            1
        );
        let revents = read_revents(&process, 0x1000);
        assert!(revents & POLLIN != 0);
        assert!(revents & POLLHUP != 0);
    }
    #[test]
    fn blocking_poll_parks_until_a_descriptor_is_ready() {
        let (_temp, mut kernel, mut process) = setup("ppoll-block");
        let (read, mut write) = PipeEnd::new(16);
        let fd = process
            .fds
            .insert(FileDescriptor::PipeRead(read))
            .unwrap();
        let child = process.fork_child(1000, process.pid());
        kernel.processes.insert(1000, child);
        write_pollfd(&mut process, 0x1000, fd, POLLIN);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::PPOLL,
                [0x1000, 1, 0, 0, 0, 0]
            ),
            0
        );
        assert!(process.current_thread().blocked);
        assert_eq!(kernel.poll_waiters, 1);
        write.write(b"x").unwrap();
        kernel.try_complete_poll_waits(&mut process);
        assert!(!process.current_thread().blocked);
        assert!(process.current_thread().poll_wait.is_none());
        assert_eq!(process.current_thread().cpu.x[0], 1);
        assert_eq!(read_revents(&process, 0x1000), POLLIN);
        assert_eq!(kernel.poll_waiters, 0);
    }

    #[test]
    fn blocking_read_parks_until_data_is_available() {
        let (_temp, mut kernel, mut process) = setup("read-block");
        let (read, mut write) = PipeEnd::new(16);
        let fd = process
            .fds
            .insert(FileDescriptor::PipeRead(read))
            .unwrap();
        let child = process.fork_child(1000, process.pid());
        kernel.processes.insert(1000, child);
        assert_eq!(
            call(
                &mut kernel,
                &mut process,
                nr::READ,
                [fd as u64, 0x1000, 4, 0, 0, 0]
            ),
            0
        );
        assert!(process.current_thread().blocked);
        assert_eq!(kernel.read_waiters, 1);
        write.write(b"ab").unwrap();
        kernel.try_complete_read_waits(&mut process);
        assert!(!process.current_thread().blocked);
        assert!(process.current_thread().read_wait.is_none());
        assert_eq!(process.current_thread().cpu.x[0], 2);
        let mut got = [0u8; 2];
        process.memory.read(0x1000, &mut got).unwrap();
        assert_eq!(&got, b"ab");
        assert_eq!(kernel.read_waiters, 0);
    }

}
