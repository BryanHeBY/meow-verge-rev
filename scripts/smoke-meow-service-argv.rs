//! Run the extracted Meow core using the exact argv builder that the service
//! calls. This does not install a service or use its privileged state paths.
#[path = "../vendor/meow-verge-service-ipc/src/core/manager/launch_args.rs"]
mod launch_args;

#[cfg(target_os = "linux")]
fn main() -> std::io::Result<()> {
    use std::io::{Read, Write};
    use std::os::unix::{fs::PermissionsExt, net::UnixStream};
    use std::path::Path;
    use std::process::{Child, Command, Stdio};
    use std::thread;
    use std::time::{Duration, Instant};

    struct RunningCore(Child);
    impl Drop for RunningCore {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    let [binary, directory]: [String; 2] = std::env::args()
        .skip(1)
        .collect::<Vec<_>>()
        .try_into()
        .expect("usage: smoke-meow-service-argv PACKAGED_CORE EMPTY_PRIVATE_DIR");
    let directory = Path::new(&directory).canonicalize()?;
    assert_eq!(directory.metadata()?.permissions().mode() & 0o777, 0o700);
    assert!(directory.read_dir()?.next().is_none());
    let profile = directory.join("config.yaml");
    let endpoint = directory.join("control.sock");
    let log = directory.join("core.log");
    std::fs::write(
        &profile,
        "port: 0\nsocks-port: 0\nmixed-port: 0\nallow-lan: false\nbind-address: 127.0.0.1\n\
         external-controller: \"\"\nipv6: false\ntun: {enable: false}\ndns: {enable: false}\n\
         mode: rule\nrules: [\"MATCH,REJECT\"]\n",
    )?;
    let args = launch_args::core_argv(
        directory.to_str().expect("UTF-8 fixture directory"),
        profile.to_str().expect("UTF-8 fixture profile"),
        endpoint.to_str().expect("UTF-8 fixture socket"),
        false,
    );
    let log_handle = std::fs::File::create(&log)?;
    let mut core = RunningCore(
        Command::new(Path::new(&binary).canonicalize()?)
            .args(args)
            .current_dir(&directory)
            .env_remove("CLASH_HOME_DIR")
            .stdin(Stdio::null())
            .stdout(log_handle.try_clone()?)
            .stderr(log_handle)
            .spawn()?,
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut stream = loop {
        if let Some(exit) = core.0.try_wait()? {
            panic!(
                "packaged core rejected helper launch: {exit}\n{}",
                std::fs::read_to_string(&log)?
            );
        }
        match UnixStream::connect(&endpoint) {
            Ok(stream) => break stream,
            Err(error) if Instant::now() < deadline => {
                if !matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
                ) {
                    return Err(error);
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(error) => panic!(
                "private controller unavailable: {error}\n{}",
                std::fs::read_to_string(&log)?
            ),
        }
    };
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    stream.write_all(b"GET /version HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
    let mut response = String::new();
    stream.take(8192).read_to_string(&mut response)?;
    assert!(
        response.starts_with("HTTP/1.1 200 ") && response.contains("\"version\""),
        "packaged core did not answer Unix /version: {response}"
    );
    println!("packaged Meow reached private Unix /version using service argv");
    Ok(())
}
