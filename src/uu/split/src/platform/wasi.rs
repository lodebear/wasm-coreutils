// This file is part of the uutils coreutils package.
//
// For the full copyright and license information, please view the LICENSE
// file that was distributed with this source code.
use std::ffi::OsStr;
use std::io::{BufWriter, Error, ErrorKind, Result, Write};
use std::path::Path;
#[cfg(target_env = "p1")]
use std::thread::JoinHandle;

use uucore::error::USimpleError;
use uucore::fs;
use uucore::show;
use uucore::translate;

#[cfg(target_env = "p1")]
#[repr(C)]
struct MonocpExecContext {
    argv_ptr: u32,
    argv_len: u32,
    cwd_ptr: u32,
    cwd_len: u32,
}

#[cfg(target_env = "p1")]
#[link(wasm_import_module = "monocp")]
unsafe extern "C" {
    #[link_name = "exec_with_context"]
    fn monocp_exec_with_context(
        ctx_ptr: *const u8,
        ctx_len: usize,
        stdin_handle: u32,
        stdout_handle: u32,
        stderr_handle: u32,
    ) -> i32;
    #[link_name = "pipe_create"]
    fn monocp_pipe_create(read_handle_ptr: *mut u32, write_handle_ptr: *mut u32) -> i32;
    #[link_name = "pipe_write"]
    fn monocp_pipe_write(
        handle: u32,
        buf_ptr: *const u8,
        buf_len: u32,
        nwritten_ptr: *mut u32,
    ) -> i32;
    #[link_name = "pipe_close"]
    fn monocp_pipe_close(handle: u32) -> i32;
}

#[cfg(target_env = "p2")]
mod monocp_p2 {
    wit_bindgen::generate!({
        path: "wit",
        world: "monocp-world",
    });
}

#[cfg(target_env = "p2")]
use monocp_p2::monocp::host::monocp;

#[cfg(target_env = "p1")]
fn errno_to_error(errno: i32) -> std::io::Error {
    let kind = match errno {
        8 => ErrorKind::BrokenPipe,    // wasiErrnoBadf
        28 => ErrorKind::InvalidInput, // wasiErrnoInval
        29 => ErrorKind::Other,        // wasiErrnoIo
        _ => ErrorKind::Other,
    };
    Error::new(kind, format!("pipe error: {errno}"))
}

#[derive(Debug)]
struct PipeReader {
    handle: u32,
}

impl PipeReader {
    fn handle(&self) -> u32 {
        self.handle
    }
}

impl Drop for PipeReader {
    fn drop(&mut self) {
        if self.handle == 0 {
            return;
        }

        #[cfg(target_env = "p1")]
        unsafe {
            let _ = monocp_pipe_close(self.handle);
        }

        #[cfg(target_env = "p2")]
        {
            monocp::pipe_close(self.handle);
        }
    }
}

#[derive(Debug)]
struct PipeWriter {
    handle: u32,
}

impl Drop for PipeWriter {
    fn drop(&mut self) {
        if self.handle == 0 {
            return;
        }

        #[cfg(target_env = "p1")]
        unsafe {
            let _ = monocp_pipe_close(self.handle);
        }

        #[cfg(target_env = "p2")]
        {
            monocp::pipe_close(self.handle);
        }
    }
}

impl Write for PipeWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }

        #[cfg(target_env = "p1")]
        {
            let mut nwritten = 0_u32;
            let rc = unsafe {
                monocp_pipe_write(self.handle, buf.as_ptr(), buf.len() as u32, &mut nwritten)
            };
            if rc != 0 {
                return Err(errno_to_error(rc));
            }
            return Ok(nwritten as usize);
        }

        #[cfg(target_env = "p2")]
        {
            return Ok(monocp::pipe_write(self.handle, buf) as usize);
        }

        #[allow(unreachable_code)]
        Ok(0)
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

fn pipe() -> Result<(PipeReader, PipeWriter)> {
    #[cfg(target_env = "p1")]
    {
        let mut read_handle = 0_u32;
        let mut write_handle = 0_u32;
        let rc = unsafe { monocp_pipe_create(&mut read_handle, &mut write_handle) };
        if rc != 0 {
            return Err(errno_to_error(rc));
        }
        return Ok((
            PipeReader {
                handle: read_handle,
            },
            PipeWriter {
                handle: write_handle,
            },
        ));
    }

    #[cfg(target_env = "p2")]
    {
        let handles = monocp::pipe_create();
        return Ok((
            PipeReader {
                handle: handles.read,
            },
            PipeWriter {
                handle: handles.write,
            },
        ));
    }

    #[allow(unreachable_code)]
    Err(Error::other("unsupported target"))
}

struct FilterWriter {
    writer: Option<PipeWriter>,
    #[cfg(target_env = "p1")]
    join: Option<JoinHandle<i32>>,
    #[cfg(target_env = "p2")]
    child: u64,
}

impl FilterWriter {
    fn new(command: &str, filepath: &str) -> Result<Self> {
        let (reader, writer) = pipe()?;
        #[cfg(target_env = "p1")]
        let join = {
            let command = format!("export FILE={}; {}", shell_escape(filepath), command);
            std::thread::spawn(move || run_filter_command(command, reader))
        };
        // The host runs the child concurrently. Preview 2 has no guest threads.
        #[cfg(target_env = "p2")]
        let child = spawn_filter(command, filepath, reader)?;
        Ok(Self {
            writer: Some(writer),
            #[cfg(target_env = "p1")]
            join: Some(join),
            #[cfg(target_env = "p2")]
            child,
        })
    }
}

impl Write for FilterWriter {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        match self.writer.as_mut() {
            Some(writer) => writer.write(buf),
            None => Err(Error::new(ErrorKind::BrokenPipe, "filter writer closed")),
        }
    }

    fn flush(&mut self) -> Result<()> {
        match self.writer.as_mut() {
            Some(writer) => writer.flush(),
            None => Ok(()),
        }
    }
}

impl Drop for FilterWriter {
    fn drop(&mut self) {
        // Send EOF before waiting so the filter can finish reading.
        self.writer.take();
        #[cfg(target_env = "p1")]
        let status = {
            let Some(join) = self.join.take() else {
                return;
            };
            join.join()
        };
        #[cfg(target_env = "p2")]
        let status = {
            let status = monocp::wait_child(self.child);
            monocp::close_child(self.child);
            status
        };
        match status {
            Ok(exit_code) => {
                if exit_code < 0 {
                    show!(USimpleError::new(
                        1,
                        translate!("split-error-shell-process-terminated")
                    ));
                } else if exit_code != 0 {
                    show!(USimpleError::new(
                        1,
                        translate!("split-error-shell-process-returned", "code" => exit_code)
                    ));
                }
            }
            Err(_) => {
                show!(USimpleError::new(
                    1,
                    translate!("split-error-shell-process-terminated")
                ));
            }
        }
    }
}

#[cfg(target_env = "p1")]
fn run_filter_command(command: String, reader: PipeReader) -> i32 {
    let argv = build_argv(&[
        "brush",
        "--noprofile",
        "--norc",
        "--no-config",
        "-c",
        &command,
    ]);
    let cwd = String::new();
    let Ok(argv_ptr) = u32::try_from(argv.as_ptr() as usize) else {
        return -1;
    };
    let Ok(argv_len) = u32::try_from(argv.len()) else {
        return -1;
    };
    let Ok(cwd_ptr) = u32::try_from(cwd.as_ptr() as usize) else {
        return -1;
    };
    let Ok(cwd_len) = u32::try_from(cwd.len()) else {
        return -1;
    };
    let exec_context = MonocpExecContext {
        argv_ptr,
        argv_len,
        cwd_ptr,
        cwd_len,
    };
    let ctx_ptr = std::ptr::from_ref(&exec_context).cast::<u8>();
    let ctx_len = std::mem::size_of::<MonocpExecContext>();
    let exit_code = unsafe { monocp_exec_with_context(ctx_ptr, ctx_len, reader.handle(), 0, 0) };
    drop(reader);
    exit_code
}

#[cfg(target_env = "p2")]
fn spawn_filter(command: &str, filepath: &str, reader: PipeReader) -> Result<u64> {
    let argv = [
        "brush",
        "--noprofile",
        "--norc",
        "--no-config",
        "-c",
        command,
    ]
    .map(str::to_owned);
    let cwd = std::env::var("PWD").map_err(Error::other)?;
    let fds = [monocp::FdBinding {
        fd: 0,
        target: monocp::FdTarget::PipeRead(reader.handle()),
    }];
    let mut env: Vec<_> = std::env::vars()
        .filter(|(name, _)| name != "FILE")
        .collect();
    env.push(("FILE".to_owned(), filepath.to_owned()));
    monocp::spawn_with_context(&argv, &cwd, &fds, &env).map_err(Error::other)
}

#[cfg(target_env = "p1")]
fn build_argv(args: &[&str]) -> Vec<u8> {
    let mut argv: Vec<u8> = Vec::new();
    for arg in args {
        argv.extend_from_slice(arg.as_bytes());
        argv.push(0);
    }
    argv
}

#[cfg(target_env = "p1")]
fn shell_escape(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    let mut escaped = String::from("'");
    for ch in value.chars() {
        if ch == '\'' {
            escaped.push_str("'\"'\"'");
        } else {
            escaped.push(ch);
        }
    }
    escaped.push('\'');
    escaped
}

/// Instantiate either a file writer or a "write to shell process's stdin" writer
pub fn instantiate_current_writer(
    filter: Option<&str>,
    filename: &str,
    is_new: bool,
) -> Result<BufWriter<Box<dyn Write>>> {
    match filter {
        None => {
            let file = if is_new {
                std::fs::OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(Path::new(&filename))
                    .map_err(|e| match e.kind() {
                        ErrorKind::IsADirectory => Error::other(
                            translate!("split-error-is-a-directory", "dir" => filename),
                        ),
                        _ => Error::other(
                            translate!("split-error-unable-to-open-file", "file" => filename),
                        ),
                    })?
            } else {
                std::fs::OpenOptions::new()
                    .append(true)
                    .open(Path::new(&filename))
                    .map_err(|_| {
                        Error::other(
                            translate!("split-error-unable-to-reopen-file", "file" => filename),
                        )
                    })?
            };
            Ok(BufWriter::new(Box::new(file) as Box<dyn Write>))
        }
        Some(filter_command) => Ok(BufWriter::new(Box::new(
            FilterWriter::new(filter_command, filename)?,
        ) as Box<dyn Write>)),
    }
}

pub fn paths_refer_to_same_file(p1: &OsStr, p2: &OsStr) -> bool {
    if p1 == "-" || p2 == "-" {
        return false;
    }
    fs::paths_refer_to_same_file(Path::new(p1), Path::new(p2), true)
}
