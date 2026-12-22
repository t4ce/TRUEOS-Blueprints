#![no_std]

use trueos::hid::{
    MOUSE_MOTION_EASING_FAST_LINEAR, MOUSE_MOTION_EASING_NATURAL, MOUSE_MOTION_FLAG_CLEAR_QUEUE,
    MOUSE_MOTION_OPCODE_BUTTONS, MOUSE_MOTION_OPCODE_STROKE, MOUSE_MOTION_PATH_CUBIC,
    MOUSE_MOTION_PATH_LINE, MouseMotionCommand, VCursor,
};
use trueos::hyperv_mcp::{self, AppHandle, DockCorner};
use trueos::logl::{self, level};
use trueos::ui4_scene::output_dimensions;
use trueos::{clock, rng, vshell, vsys};

const WINDOW_WIDTH: u32 = 480;
const WINDOW_HEIGHT: u32 = 320;
const ORBIT_RADIUS: i32 = 300;
const PRIMARY_BUTTON: u32 = 1 << 0;
const SECONDARY_BUTTON: u32 = 1 << 1;
const ORBIT_CONTROL_PERCENT: i32 = 13;
const MIN_CLOSE_DELAY_MS: u64 = 2_000;
const MAX_CLOSE_DELAY_MS: u64 = 5_000;
const KEEP_OPEN_START_INDEX: usize = 4;
const LICO_MCP_DELAY_MS: u64 = 2_000;
const LICO_MCP_RETRY_MS: u64 = 500;
const LICO_MCP_MAX_ATTEMPTS: u32 = 60;
const LICO_MCP_URL: &str = "http://127.0.0.1:42127/mcp";
const LICO_MCP_HOST: &str = "127.0.0.1:42127";
const LICO_MCP_PORT: u16 = 42127;
const AF_INET: i32 = 2;
const SOCK_STREAM: i32 = 1;
const IPPROTO_TCP: i32 = 6;
const SHUT_RDWR: u32 = 2;

unsafe extern "C" {
    fn trueos_cabi_socket_tcp_open(domain: i32, socket_type: i32, protocol: i32) -> i32;
    fn trueos_cabi_socket_tcp_close(socket_id: u32) -> i32;
    fn trueos_cabi_socket_tcp_connect_v4(
        socket_id: u32,
        addr_be: u32,
        port_be: u16,
        nonblocking: u32,
    ) -> i32;
    fn trueos_cabi_socket_tcp_send(
        socket_id: u32,
        data_ptr: *const u8,
        data_len: usize,
    ) -> isize;
    fn trueos_cabi_socket_tcp_recv(
        socket_id: u32,
        out_ptr: *mut u8,
        out_cap: usize,
        flags: i32,
        nonblocking: u32,
        timeout_ms: u64,
    ) -> isize;
    fn trueos_cabi_socket_tcp_shutdown(socket_id: u32, how: u32) -> i32;
}
const QUADRANT_HOLD_MS: u64 = 30_000;
const CLOSE_STEP_DELAY_MS: u64 = 1_000;
// Counter-clockwise around the UI4 dock: TopLeft -> BottomLeft -> BottomRight -> TopRight.
const CLOSE_ORDER_CCW: [usize; 4] = [0, 2, 3, 1];
const RUNLOG_PATH: &[u8] = b"runlog.txt";

#[derive(Clone, Copy)]
struct QuadrantLaunch {
    label: &'static str,
    app_id: &'static str,
    corner: DockCorner,
    x_quarter: i32,
    y_quarter: i32,
}

const QUADRANT_LAUNCHES: [QuadrantLaunch; 4] = [
    QuadrantLaunch {
        label: "hello-quad-hull",
        app_id: "hull",
        corner: DockCorner::TopLeft,
        x_quarter: 0,
        y_quarter: 0,
    },
    QuadrantLaunch {
        label: "hello-quad-lico",
        app_id: "lico",
        corner: DockCorner::TopRight,
        x_quarter: 4,
        y_quarter: 0,
    },
    QuadrantLaunch {
        label: "hello-quad-ratatest",
        app_id: "ratatest",
        corner: DockCorner::BottomLeft,
        x_quarter: 0,
        y_quarter: 4,
    },
    QuadrantLaunch {
        label: "hello-quad-td",
        app_id: "td",
        corner: DockCorner::BottomRight,
        x_quarter: 4,
        y_quarter: 4,
    },
];

#[derive(Clone, Copy)]
struct Orbit {
    label: &'static str,
    start: usize,
    radius_multiple: i32,
    clockwise: bool,
}

const ORBITS: [Orbit; 8] = [
    Orbit {
        label: "hello-orbit-a",
        start: 0,
        radius_multiple: 0,
        clockwise: true,
    },
    Orbit {
        label: "hello-orbit-b",
        start: 3,
        radius_multiple: 1,
        clockwise: false,
    },
    Orbit {
        label: "hello-orbit-c",
        start: 6,
        radius_multiple: 2,
        clockwise: true,
    },
    Orbit {
        label: "hello-orbit-d",
        start: 9,
        radius_multiple: 3,
        clockwise: false,
    },
    Orbit {
        label: "hello-orbit-e",
        start: 11,
        radius_multiple: 1,
        clockwise: false,
    },
    Orbit {
        label: "hello-orbit-f",
        start: 0,
        radius_multiple: 2,
        clockwise: true,
    },
    Orbit {
        label: "hello-orbit-g",
        start: 13,
        radius_multiple: 2,
        clockwise: true,
    },
    Orbit {
        label: "hello-orbit-h",
        start: 1,
        radius_multiple: 3,
        clockwise: false,
    },
];

struct WindowRun {
    window: u32,
    cursor: Option<VCursor>,
    close_at_ms: Option<u64>,
}

struct SoftRng(u64);

impl SoftRng {
    fn close_delay_ms(&mut self) -> u64 {
        // PlotTwist uses the same xorshift stream for demo randomness.
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        MIN_CLOSE_DELAY_MS + self.0 % (MAX_CLOSE_DELAY_MS - MIN_CLOSE_DELAY_MS + 1)
    }
}

// Sixteen points keep each program comfortably below the mediated cursor's
// bounded queue while cubic controls turn the polygon into a smooth circle.
const ORBIT_POINTS: [(i32, i32); 16] = [
    orbit_point(100, 0),
    orbit_point(92, 38),
    orbit_point(71, 71),
    orbit_point(38, 92),
    orbit_point(0, 100),
    orbit_point(-38, 92),
    orbit_point(-71, 71),
    orbit_point(-92, 38),
    orbit_point(-100, 0),
    orbit_point(-92, -38),
    orbit_point(-71, -71),
    orbit_point(-38, -92),
    orbit_point(0, -100),
    orbit_point(38, -92),
    orbit_point(71, -71),
    orbit_point(92, -38),
];

const fn orbit_point(x_percent: i32, y_percent: i32) -> (i32, i32) {
    (
        x_percent * ORBIT_RADIUS / 100,
        y_percent * ORBIT_RADIUS / 100,
    )
}

fn main() {
    let start_ms = clock::monotonic_millis();
    let (output_width, output_height) = match output_dimensions() {
        Ok(dimensions) => dimensions,
        Err(error) => {
            logl::log(
                level::ERROR,
                format_args!("hello_world: UI4 output dimensions unavailable: {error:?}"),
            );
            return;
        }
    };
    logl::log(
        level::INFO,
        format_args!(
            "hello_world: runlog write #1 (start) path={} start_ms={start_ms} output={}x{}",
            core::str::from_utf8(RUNLOG_PATH).unwrap_or("runlog.txt"),
            output_width,
            output_height
        ),
    );
    write_runlog(
        b"start",
        start_ms,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        output_width,
        output_height,
    );
    let center = ((output_width / 2) as i32, (output_height / 2) as i32);
    let mut windows = [const { None }; 8];
    for (index, orbit) in ORBITS.into_iter().enumerate() {
        let (x, y) = orbit_position(center, orbit.start, orbit.radius_multiple);
        let mut spawned = None;
        for attempt in 1..=5 {
            match vshell::spawn_window(
                x - WINDOW_WIDTH as i32 / 2,
                y - WINDOW_HEIGHT as i32 / 2,
                WINDOW_WIDTH,
                WINDOW_HEIGHT,
            ) {
                Ok(window) => {
                    spawned = Some(WindowRun {
                        window,
                        cursor: None,
                        close_at_ms: None,
                    });
                    break;
                }
                Err(-3) if attempt < 5 => {
                    logl::log(
                        level::WARN,
                        format_args!(
                            "hello_world: shell spawn retry label={} attempt={attempt} error=-3",
                            orbit.label
                        ),
                    );
                    vsys::poll_once();
                    vsys::sleep_ms(250);
                }
                Err(error) => {
                    logl::log(
                        level::ERROR,
                        format_args!(
                            "hello_world: shell spawn failed label={} attempt={attempt} error={error}",
                            orbit.label
                        ),
                    );
                    break;
                }
            }
        }
        windows[index] = spawned;
        vsys::poll_once();
        vsys::sleep_ms(250);
    }

    for (slot, orbit) in windows.iter_mut().zip(ORBITS) {
        let Some(run) = slot else { continue };
        match VCursor::request(orbit.label) {
            Ok(cursor) => {
                if let Err(error) = start_orbit(&cursor, center, orbit) {
                    logl::log(
                        level::ERROR,
                        format_args!(
                            "hello_world: cursor program failed window={} error={error}",
                            run.window
                        ),
                    );
                    release_cursor(cursor);
                    continue;
                }
                logl::log(
                    level::INFO,
                    format_args!(
                        "hello_world: pair ready window={} cursor_handle={} cursor_slot={}",
                        run.window,
                        cursor.handle(),
                        cursor.slot_id(),
                    ),
                );
                run.cursor = Some(cursor);
            }
            Err(error) => {
                logl::log(
                    level::ERROR,
                    format_args!(
                        "hello_world: cursor request failed window={} error={error}",
                        run.window
                    ),
                );
            }
        }
    }

    let mut soft_rng = SoftRng((rng::u64() ^ clock::monotonic_nanos()).max(1));
    let mut quad_launched = [
        windows[KEEP_OPEN_START_INDEX].is_none(),
        windows[KEEP_OPEN_START_INDEX + 1].is_none(),
        windows[KEEP_OPEN_START_INDEX + 2].is_none(),
        windows[KEEP_OPEN_START_INDEX + 3].is_none(),
    ];
    let mut lico_mcp_at_ms: Option<u64> = None;
    let mut lico_mcp_sent = false;
    let mut lico_mcp_attempts: u32 = 0;
    let mut close_quads_at_ms: Option<u64> = None;
    let mut kept_cursors: [Option<VCursor>; 4] = [None, None, None, None];
    let mut kept_handles: [Option<AppHandle>; 4] = [None, None, None, None];
    let mut report_written = false;

    while windows.iter().any(Option::is_some)
        || quad_launched.iter().any(|&done| !done)
        || (lico_mcp_at_ms.is_some() && !lico_mcp_sent)
    {
        for (index, slot) in windows.iter_mut().enumerate() {
            let Some(run) = slot else { continue };
            if index >= KEEP_OPEN_START_INDEX {
                let q = index - KEEP_OPEN_START_INDEX;
                if quad_launched[q] {
                    if let Some(base_deadline) = close_quads_at_ms {
                        let step = CLOSE_ORDER_CCW
                            .iter()
                            .position(|&idx| idx == q)
                            .unwrap_or(0) as u64;
                        let deadline =
                            base_deadline.saturating_add(step * CLOSE_STEP_DELAY_MS);
                        if clock::monotonic_millis() >= deadline {
                            if QUADRANT_LAUNCHES[q].app_id == "lico" {
                                match lico_mcp_call(2, "stop_playback") {
                                    Ok(bytes) => logl::log(
                                        level::INFO,
                                        format_args!(
                                            "hello_world: lico mcp stop_playback ok bytes={bytes}"
                                        ),
                                    ),
                                    Err(err) => logl::log(
                                        level::WARN,
                                        format_args!(
                                            "hello_world: lico mcp stop_playback failed err={err}"
                                        ),
                                    ),
                                }
                            }
                            if let Some(handle) = kept_handles[q].take() {
                                match hyperv_mcp::stop_app(handle) {
                                    Ok(()) => logl::log(
                                        level::INFO,
                                        format_args!(
                                            "hello_world: hyperv_mcp stop_app ok handle={} window={}",
                                            handle.0, run.window
                                        ),
                                    ),
                                    Err(error) => logl::log(
                                        level::WARN,
                                        format_args!(
                                            "hello_world: hyperv_mcp stop_app failed handle={} window={} error={error}",
                                            handle.0, run.window
                                        ),
                                    ),
                                }
                            }
                            if let Some(run) = slot.take() {
                                finish_window(run);
                            }
                            if let Some(cursor) = kept_cursors[q].take() {
                                release_cursor(cursor);
                            }
                        }
                    }
                    continue;
                }
                if let Some(cursor) = &run.cursor {
                    match cursor.idle() {
                        Ok(false) => continue,
                        Ok(true) => {}
                        Err(error) => logl::log(
                            level::ERROR,
                            format_args!(
                                "hello_world: cursor wait failed window={} error={error}",
                                run.window
                            ),
                        ),
                    }
                }
                let launch = QUADRANT_LAUNCHES[q];
                let quadrant = (q + 1) as u8;
                match vshell::dock_window_quadrant(run.window, quadrant) {
                    Ok(()) => logl::log(
                        level::INFO,
                        format_args!(
                            "hello_world: docked window={} quadrant={} label={}",
                            run.window, quadrant, launch.label
                        ),
                    ),
                    Err(error) => logl::log(
                        level::WARN,
                        format_args!(
                            "hello_world: dock_window_quadrant failed window={} quadrant={} label={} error={error}",
                            run.window, quadrant, launch.label
                        ),
                    ),
                }
                match hyperv_mcp::start_app_in_window(launch.app_id, launch.corner, run.window) {
                    Ok(handle) => {
                        kept_handles[q] = Some(handle);
                        logl::log(
                            level::INFO,
                            format_args!(
                                "hello_world: hyperv_mcp start_app label={} app={} handle={} window={} elapsed_ms={}",
                                launch.label,
                                launch.app_id,
                                handle.0,
                                run.window,
                                clock::monotonic_millis().saturating_sub(start_ms)
                            ),
                        );
                    }
                    Err(error) => {
                        logl::log(
                            level::WARN,
                            format_args!(
                                "hello_world: hyperv_mcp start_app failed label={} app={} error={error}",
                                launch.label, launch.app_id
                            ),
                        );
                    }
                }
                if launch.app_id == "lico" {
                    lico_mcp_at_ms = Some(clock::monotonic_millis().saturating_add(LICO_MCP_DELAY_MS));
                }
                kept_cursors[q] = run.cursor.take();
                quad_launched[q] = true;
                continue;
            }

            if run.close_at_ms.is_none() {
                if let Some(cursor) = &run.cursor {
                    match cursor.idle() {
                        Ok(false) => continue,
                        Ok(true) => {}
                        Err(error) => logl::log(
                            level::ERROR,
                            format_args!(
                                "hello_world: cursor wait failed window={} error={error}",
                                run.window
                            ),
                        ),
                    }
                }
                let delay_ms = soft_rng.close_delay_ms();
                run.close_at_ms = Some(clock::monotonic_millis().saturating_add(delay_ms));
                logl::log(
                    level::INFO,
                    format_args!(
                        "hello_world: shell window {} closing in {delay_ms} ms",
                        run.window
                    ),
                );
            }
            if run
                .close_at_ms
                .is_some_and(|deadline| clock::monotonic_millis() >= deadline)
                && let Some(run) = slot.take()
            {
                finish_window(run);
            }
        }

        if let Some(deadline) = lico_mcp_at_ms
            && !lico_mcp_sent
            && clock::monotonic_millis() >= deadline
        {
            lico_mcp_attempts += 1;
            match lico_mcp_call(1, "start_playback") {
                Ok(bytes) => {
                    logl::log(
                        level::INFO,
                        format_args!(
                            "hello_world: lico mcp start_playback ok url={LICO_MCP_URL} bytes={bytes} attempt={lico_mcp_attempts} elapsed_ms={}",
                            clock::monotonic_millis().saturating_sub(start_ms)
                        ),
                    );
                    lico_mcp_sent = true;
                }
                Err(err) if lico_mcp_attempts < LICO_MCP_MAX_ATTEMPTS => {
                    logl::log(
                        level::INFO,
                        format_args!(
                            "hello_world: lico mcp start_playback retry err={err} attempt={lico_mcp_attempts} elapsed_ms={}",
                            clock::monotonic_millis().saturating_sub(start_ms)
                        ),
                    );
                    lico_mcp_at_ms =
                        Some(clock::monotonic_millis().saturating_add(LICO_MCP_RETRY_MS));
                }
                Err(err) => {
                    logl::log(
                        level::WARN,
                        format_args!(
                            "hello_world: lico mcp start_playback failed url={LICO_MCP_URL} err={err} attempts={lico_mcp_attempts} elapsed_ms={}",
                            clock::monotonic_millis().saturating_sub(start_ms)
                        ),
                    );
                    lico_mcp_sent = true;
                }
            }
        }

        if !report_written
            && quad_launched.iter().all(|&done| done)
            && lico_mcp_sent
        {
            let launch_ms = clock::monotonic_millis().saturating_sub(start_ms);
            let bench = run_end_bench(5_000, 100);
            let total_ms = clock::monotonic_millis().saturating_sub(start_ms);
            logl::log(
                level::INFO,
                format_args!(
                    "hello_world: runlog write #2 (complete) launch_ms={launch_ms} bench_ms={} total_ms={total_ms} iters={} poll_min_ns={} poll_avg_ns={} poll_max_ns={} markers={} quadrants=4 hold_ms={QUADRANT_HOLD_MS}",
                    bench.elapsed_ms,
                    bench.iters,
                    bench.min_ns,
                    bench.avg_ns,
                    bench.max_ns,
                    bench.markers
                ),
            );
            write_runlog(
                b"complete",
                start_ms,
                launch_ms,
                bench.elapsed_ms,
                total_ms,
                bench.iters,
                bench.min_ns,
                bench.avg_ns,
                bench.max_ns,
                bench.markers,
                output_width,
                output_height,
            );
            close_quads_at_ms = Some(clock::monotonic_millis().saturating_add(QUADRANT_HOLD_MS));
            report_written = true;
        }

        vsys::poll_once();
        vsys::sleep_ms(8);
    }

    // Ensure any remaining HyperVMCP handles and cursors are released cleanly.
    for handle in kept_handles.into_iter().flatten() {
        let _ = hyperv_mcp::stop_app(handle);
    }
    for cursor in kept_cursors.into_iter().flatten() {
        release_cursor(cursor);
    }
}

struct StackBuf {
    buf: [u8; 256],
    len: usize,
}

impl StackBuf {
    const fn new() -> Self {
        Self {
            buf: [0; 256],
            len: 0,
        }
    }

    fn as_bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

impl core::fmt::Write for StackBuf {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let bytes = s.as_bytes();
        let avail = self.buf.len().saturating_sub(self.len);
        let n = bytes.len().min(avail);
        self.buf[self.len..self.len + n].copy_from_slice(&bytes[..n]);
        self.len += n;
        Ok(())
    }
}

fn lico_mcp_call(id: u32, tool_name: &str) -> Result<usize, i32> {
    use core::fmt::Write;

    let mut body = StackBuf::new();
    let _ = write!(
        body,
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"tools/call\",\"params\":{{\"name\":\"{tool_name}\",\"arguments\":{{}}}}}}"
    );
    let body_bytes = body.as_bytes();

    let mut req = StackBuf::new();
    let _ = write!(
        req,
        "POST /mcp HTTP/1.1\r\nHost: {LICO_MCP_HOST}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body_bytes.len()
    );
    let req_bytes = req.as_bytes();

    let socket_id = unsafe { trueos_cabi_socket_tcp_open(AF_INET, SOCK_STREAM, IPPROTO_TCP) };
    if socket_id < 0 {
        return Err(socket_id);
    }
    let socket_id = socket_id as u32;

    let addr_be = u32::from_be_bytes([127, 0, 0, 1]);
    let port_be = LICO_MCP_PORT.to_be();
    let rc = unsafe { trueos_cabi_socket_tcp_connect_v4(socket_id, addr_be, port_be, 0) };
    if rc < 0 {
        unsafe { trueos_cabi_socket_tcp_close(socket_id) };
        return Err(rc);
    }

    let send_all = |data: &[u8]| -> Result<(), i32> {
        let mut sent = 0usize;
        while sent < data.len() {
            let n = unsafe {
                trueos_cabi_socket_tcp_send(socket_id, data[sent..].as_ptr(), data.len() - sent)
            };
            if n <= 0 {
                return Err(n as i32);
            }
            sent += n as usize;
        }
        Ok(())
    };

    if let Err(err) = send_all(req_bytes).and_then(|()| send_all(body_bytes)) {
        unsafe {
            trueos_cabi_socket_tcp_shutdown(socket_id, SHUT_RDWR);
            trueos_cabi_socket_tcp_close(socket_id);
        }
        return Err(err);
    }

    let mut resp = [0u8; 512];
    let n = unsafe {
        trueos_cabi_socket_tcp_recv(socket_id, resp.as_mut_ptr(), resp.len(), 0, 0, 2_000)
    };
    unsafe {
        trueos_cabi_socket_tcp_shutdown(socket_id, SHUT_RDWR);
        trueos_cabi_socket_tcp_close(socket_id);
    }
    if n < 0 {
        return Err(n as i32);
    }
    Ok(n as usize)
}

struct BenchStats {
    elapsed_ms: u64,
    iters: u64,
    min_ns: u64,
    avg_ns: u64,
    max_ns: u64,
    markers: u64,
}

fn run_end_bench(duration_ms: u64, target_markers: u64) -> BenchStats {
    let start_ms = clock::monotonic_millis();
    let deadline_ms = start_ms.saturating_add(duration_ms);
    let marker_step_ms = (duration_ms / target_markers.max(1)).max(1);
    let mut next_marker_ms = start_ms.saturating_add(marker_step_ms);
    let mut markers = 0u64;
    let mut iters = 0u64;
    let mut sum_ns = 0u64;
    let mut min_ns = u64::MAX;
    let mut max_ns = 0u64;

    while clock::monotonic_millis() < deadline_ms {
        let t0 = clock::monotonic_nanos();
        vsys::poll_once();
        let dt = clock::monotonic_nanos().saturating_sub(t0);
        sum_ns = sum_ns.saturating_add(dt);
        if dt < min_ns {
            min_ns = dt;
        }
        if dt > max_ns {
            max_ns = dt;
        }
        iters = iters.saturating_add(1);

        let now_ms = clock::monotonic_millis();
        if now_ms >= next_marker_ms {
            markers = markers.saturating_add(1);
            next_marker_ms = now_ms.saturating_add(marker_step_ms);
        }
    }

    let elapsed_ms = clock::monotonic_millis().saturating_sub(start_ms);
    let avg_ns = if iters > 0 { sum_ns / iters } else { 0 };
    if min_ns == u64::MAX {
        min_ns = 0;
    }
    BenchStats {
        elapsed_ms,
        iters,
        min_ns,
        avg_ns,
        max_ns,
        markers,
    }
}

#[allow(clippy::too_many_arguments)]
fn write_runlog(
    phase: &[u8],
    start_ms: u64,
    launch_ms: u64,
    bench_ms: u64,
    total_ms: u64,
    bench_iters: u64,
    poll_min_ns: u64,
    poll_avg_ns: u64,
    poll_max_ns: u64,
    markers: u64,
    width: u32,
    height: u32,
) {
    use core::fmt::Write;
    let mut buf = StackBuf::new();
    let phase_str = core::str::from_utf8(phase).unwrap_or("unknown");
    let _ = writeln!(
        buf,
        "phase={phase_str}\nstart_ms={start_ms}\nlaunch_ms={launch_ms}\nbench_ms={bench_ms}\ntotal_ms={total_ms}\nbench_iters={bench_iters}\npoll_min_ns={poll_min_ns}\npoll_avg_ns={poll_avg_ns}\npoll_max_ns={poll_max_ns}\nmarkers={markers}\noutput={width}x{height}\nquadrants=4\n"
    );
    let data = buf.as_bytes();
    match trueos::async_fs::write_file_begin_typed(
        RUNLOG_PATH,
        data.len(),
        trueos::content_identity::ContentTypeId::BLOB,
    ) {
        Ok(mut writer) => {
            if let Err(error) = writer.write_chunk(data) {
                logl::log(
                    level::WARN,
                    format_args!("hello_world: runlog write_chunk failed error={error}"),
                );
            } else if let Err(error) = trueos::async_fs::block_on(writer.commit()) {
                logl::log(
                    level::WARN,
                    format_args!("hello_world: runlog commit failed error={error}"),
                );
            }
        }
        Err(error) => {
            logl::log(
                level::WARN,
                format_args!("hello_world: runlog write_file_begin_typed failed error={error}"),
            );
        }
    }
}

fn finish_window(run: WindowRun) {
    let window = run.window;
    match vshell::close_window(window) {
        Ok(()) => logl::log(
            level::INFO,
            format_args!("hello_world: shell window {window} closed"),
        ),
        Err(error) => logl::log(
            level::ERROR,
            format_args!("hello_world: shell window {window} close failed error={error}"),
        ),
    }
    if let Some(cursor) = run.cursor {
        release_cursor(cursor);
    }
}

fn release_cursor(cursor: VCursor) {
    match cursor.close() {
        Ok(()) => logl::log(level::INFO, "hello_world: cursor released"),
        Err(error) => logl::log(
            level::ERROR,
            format_args!("hello_world: cursor release failed error={error}"),
        ),
    }
}

fn start_orbit(cursor: &VCursor, center: (i32, i32), orbit: Orbit) -> Result<(), i32> {
    let window_center = orbit_position(center, orbit.start, orbit.radius_multiple);
    cursor.submit(stroke(
        window_center.0,
        window_center.1,
        240,
        MOUSE_MOTION_EASING_FAST_LINEAR,
        MOUSE_MOTION_FLAG_CLEAR_QUEUE,
    ))?;
    queue_orbit(
        cursor,
        center,
        orbit.start,
        orbit.radius_multiple,
        orbit.clockwise,
    )
}

fn queue_orbit(
    cursor: &VCursor,
    center: (i32, i32),
    start: usize,
    radius_multiple: i32,
    clockwise: bool,
) -> Result<(), i32> {
    let window_center = orbit_position(center, start, radius_multiple);

    // Selection is deliberately a complete primary gesture. UI4 absorbs it,
    // then the separately clocked secondary gesture owns the window drag.
    cursor.submit(buttons(PRIMARY_BUTTON, 0))?;
    cursor.submit(stroke(
        window_center.0,
        window_center.1,
        72,
        MOUSE_MOTION_EASING_NATURAL,
        0,
    ))?;
    cursor.submit(buttons(0, PRIMARY_BUTTON))?;
    cursor.submit(stroke(
        window_center.0,
        window_center.1,
        96,
        MOUSE_MOTION_EASING_NATURAL,
        0,
    ))?;

    // Radius zero is the retained center reference: select it, but do not
    // start a drag program.
    if radius_multiple == 0 {
        return Ok(());
    }

    cursor.submit(buttons(SECONDARY_BUTTON, 0))?;
    let radial = scaled_orbit_point(start, radius_multiple);
    cursor.submit(stroke(
        window_center.0,
        window_center.1,
        240,
        MOUSE_MOTION_EASING_NATURAL,
        0,
    ))?;

    let direction = if clockwise { 1isize } else { -1isize };
    let mut from = radial;
    for step in 1..=ORBIT_POINTS.len() {
        let point_index = (start as isize + direction * step as isize)
            .rem_euclid(ORBIT_POINTS.len() as isize) as usize;
        let to = scaled_orbit_point(point_index, radius_multiple);
        cursor.submit(orbit_stroke(center, from, to, clockwise))?;
        from = to;
    }
    cursor.submit(buttons(0, SECONDARY_BUTTON))
}

fn scaled_orbit_point(point_index: usize, radius_multiple: i32) -> (i32, i32) {
    let radial = ORBIT_POINTS[point_index];
    (radial.0 * radius_multiple, radial.1 * radius_multiple)
}

fn orbit_position(center: (i32, i32), point_index: usize, radius_multiple: i32) -> (i32, i32) {
    let radial = scaled_orbit_point(point_index, radius_multiple);
    (center.0 + radial.0, center.1 + radial.1)
}

fn stroke(x: i32, y: i32, duration_ms: u32, easing: u8, flags: u8) -> MouseMotionCommand {
    MouseMotionCommand {
        opcode: MOUSE_MOTION_OPCODE_STROKE,
        path: MOUSE_MOTION_PATH_LINE,
        easing,
        flags,
        duration_ms,
        x,
        y,
        ..MouseMotionCommand::default()
    }
}

fn orbit_stroke(
    center: (i32, i32),
    from: (i32, i32),
    to: (i32, i32),
    clockwise: bool,
) -> MouseMotionCommand {
    let direction = if clockwise { 1 } else { -1 };
    let tangent = |point: (i32, i32)| {
        (
            direction * -point.1 * ORBIT_CONTROL_PERCENT / 100,
            direction * point.0 * ORBIT_CONTROL_PERCENT / 100,
        )
    };
    let from_tangent = tangent(from);
    let to_tangent = tangent(to);
    MouseMotionCommand {
        opcode: MOUSE_MOTION_OPCODE_STROKE,
        path: MOUSE_MOTION_PATH_CUBIC,
        easing: MOUSE_MOTION_EASING_NATURAL,
        duration_ms: 110,
        x: center.0 + to.0,
        y: center.1 + to.1,
        control1_x: center.0 + from.0 + from_tangent.0,
        control1_y: center.1 + from.1 + from_tangent.1,
        control2_x: center.0 + to.0 - to_tangent.0,
        control2_y: center.1 + to.1 - to_tangent.1,
        ..MouseMotionCommand::default()
    }
}

fn buttons(set: u32, clear: u32) -> MouseMotionCommand {
    MouseMotionCommand {
        opcode: MOUSE_MOTION_OPCODE_BUTTONS,
        buttons_set: set,
        buttons_clear: clear,
        ..MouseMotionCommand::default()
    }
}
