use std::io;

/// True: every start runs on its own for now.
pub fn first_instance() -> bool {
    true
}

pub fn release() {}

fn unsupported() -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, "not on Windows yet")
}

pub fn bind_win_esc() -> io::Result<()> {
    Err(unsupported())
}

pub fn unbind_win_esc() -> io::Result<()> {
    Err(unsupported())
}
