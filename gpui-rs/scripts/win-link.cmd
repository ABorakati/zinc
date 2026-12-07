@echo off
rem Local Windows wrapper for Rust's bundled lld-link.exe.
rem Note: kache statically parses .cmd wrappers and cannot expand %RUST_SYSROOT%, so Windows CI
rem (and local kache users) override CARGO_TARGET_X86_64_PC_WINDOWS_MSVC_LINKER with the resolved
rem path to <sysroot>\lib\rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\lld-link.exe directly.
setlocal
for /f "delims=" %%S in ('rustc --print sysroot') do set "RUST_SYSROOT=%%S"
"%RUST_SYSROOT%\lib\rustlib\x86_64-pc-windows-msvc\bin\gcc-ld\lld-link.exe" %*
exit /b %ERRORLEVEL%
