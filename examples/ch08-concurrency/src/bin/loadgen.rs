//! 极简 HTTP 压测器：只用标准库，不引入额外客户端依赖。
//!
//! 每个请求新建一条 TCP 连接，读取完整响应后统计耗时。
//! 适合对比同一台机器上不同执行方式的相对差异，不替代专业压测工具。

use std::{
    env,
    error::Error,
    io::{Read, Write},
    net::{SocketAddr, TcpStream, ToSocketAddrs},
    sync::{Arc, Barrier, Mutex},
    thread,
    time::{Duration, Instant},
};

#[derive(Debug)]
struct Args {
    url: String,
    path: String,
    concurrency: usize,
    requests: usize,
}

impl Args {
    fn parse() -> Result<Self, Box<dyn Error>> {
        let mut args = Self {
            url: "http://127.0.0.1:3000".to_owned(),
            path: "/healthz".to_owned(),
            concurrency: 8,
            requests: 40,
        };

        let mut iter = env::args().skip(1);
        while let Some(flag) = iter.next() {
            match flag.as_str() {
                "--url" => args.url = iter.next().ok_or("--url requires a value")?,
                "--path" => args.path = iter.next().ok_or("--path requires a value")?,
                "--concurrency" => {
                    let value = iter.next().ok_or("--concurrency requires a value")?;
                    args.concurrency = value.parse()?;
                }
                "--requests" => {
                    let value = iter.next().ok_or("--requests requires a value")?;
                    args.requests = value.parse()?;
                }
                "--help" | "-h" => {
                    print_help();
                    std::process::exit(0);
                }
                other => return Err(format!("unknown argument: {other}").into()),
            }
        }

        if args.concurrency == 0 || args.requests == 0 {
            return Err("concurrency and requests must be >= 1".into());
        }

        Ok(args)
    }
}

fn print_help() {
    println!(
        "usage: loadgen [--url http://127.0.0.1:3000] [--path /healthz] \
         [--concurrency 8] [--requests 40]"
    );
}

fn parse_addr(url: &str) -> Result<(SocketAddr, String), Box<dyn Error>> {
    let authority = url
        .strip_prefix("http://")
        .ok_or("only http:// URLs are supported")?;
    let authority = authority.trim_end_matches('/');
    let addr = authority
        .to_socket_addrs()?
        .next()
        .ok_or("URL resolved to no socket address")?;
    Ok((addr, authority.to_owned()))
}

fn request_once(addr: SocketAddr, host: &str, path: &str) -> Result<(), Box<dyn Error>> {
    let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
    stream.set_read_timeout(Some(Duration::from_secs(30)))?;
    stream.set_write_timeout(Some(Duration::from_secs(30)))?;

    let request = format!("GET {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n");
    stream.write_all(request.as_bytes())?;

    let mut response = Vec::new();
    stream.read_to_end(&mut response)?;

    let status = response
        .split(|byte| *byte == b'\n')
        .next()
        .and_then(|line| std::str::from_utf8(line).ok())
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse::<u16>().ok());

    match status {
        Some(200..=299) => Ok(()),
        Some(code) => Err(format!("unexpected status {code}").into()),
        None => Err("invalid HTTP response".into()),
    }
}

fn percentile(sorted: &[u128], fraction: f64) -> u128 {
    if sorted.is_empty() {
        return 0;
    }
    let index = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted[index]
}

fn main() -> Result<(), Box<dyn Error>> {
    let args = Args::parse()?;
    let (addr, host) = parse_addr(&args.url)?;

    let per_thread = args.requests / args.concurrency;
    let remainder = args.requests % args.concurrency;

    let latencies = Arc::new(Mutex::new(Vec::with_capacity(args.requests)));
    let errors = Arc::new(Mutex::new(Vec::new()));
    let barrier = Arc::new(Barrier::new(args.concurrency + 1));

    let started = Instant::now();
    let mut handles = Vec::with_capacity(args.concurrency);

    for index in 0..args.concurrency {
        let count = per_thread + usize::from(index < remainder);
        let latencies = Arc::clone(&latencies);
        let errors = Arc::clone(&errors);
        let barrier = Arc::clone(&barrier);
        let host = host.clone();
        let path = args.path.clone();

        handles.push(thread::spawn(move || {
            barrier.wait();

            for _ in 0..count {
                let request_started = Instant::now();
                match request_once(addr, &host, &path) {
                    Ok(()) => latencies
                        .lock()
                        .expect("latency mutex")
                        .push(request_started.elapsed().as_micros()),
                    Err(error) => errors.lock().expect("error mutex").push(error.to_string()),
                }
            }
        }));
    }

    barrier.wait();
    for handle in handles {
        handle.join().expect("loadgen thread panicked");
    }
    let elapsed = started.elapsed();

    let mut latencies = latencies.lock().expect("latency mutex");
    latencies.sort_unstable();
    let ok = latencies.len();
    let errors = errors.lock().expect("error mutex");

    println!(
        "requests={} ok={} errors={} concurrency={} total={:.1}ms throughput={:.1} req/s p50={:.1}ms p95={:.1}ms",
        args.requests,
        ok,
        errors.len(),
        args.concurrency,
        elapsed.as_secs_f64() * 1_000.0,
        ok as f64 / elapsed.as_secs_f64(),
        percentile(&latencies, 0.50) as f64 / 1_000.0,
        percentile(&latencies, 0.95) as f64 / 1_000.0,
    );

    for error in errors.iter().take(5) {
        eprintln!("error: {error}");
    }

    Ok(())
}
