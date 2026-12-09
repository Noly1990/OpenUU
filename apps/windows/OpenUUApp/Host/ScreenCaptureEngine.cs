using System.Diagnostics;

namespace OpenUU.Host;

using OpenUU.Shared;

/// <summary>
/// Captures a single Windows <c>HWND</c> (via DWM composition surface <c>PrintWindow(PW_RENDERFULLCONTENT)</c>)
/// or the primary monitor (via DXGI <c>IDXGIOutputDuplication</c> with GDI fallback), skips unchanged idle frames,
/// and encodes into low-latency Annex-B H.264 / HEVC via <c>openuu_win_media.dll</c>.
/// </summary>
public sealed record ClientStreamQualityConfig(
    uint Mode = 0, // 0=Auto, 1=High, 2=Balanced, 3=Smooth, 4=Low
    int MaxLongEdge = 0,
    int MaxFps = 0,
    int MaxBitrateKbps = 0,
    bool PreferHevc = false,
    bool HevcUnsupported = false
);

public sealed unsafe class ScreenCaptureEngine : IDisposable
{
    public delegate void EncodedFrameHandler(
        byte codec,
        byte flags,
        uint windowId,
        ulong ptsUs,
        ushort reportedWidth,
        ushort reportedHeight,
        ReadOnlySpan<byte> annexBData
    );

    public EncodedFrameHandler? OnEncodedFrame { get; set; }
    public Action? OnSecureDesktopBlocked { get; set; }

    private readonly object _sync = new();
    private CancellationTokenSource? _cts;
    private Task? _loopTask;

    private IntPtr _targetHwnd;
    private uint _targetWindowId;
    private bool _isFullDesktop;
    private bool _isFloatingPopover;

    private float _logicalWidth;
    private float _logicalHeight;
    private int _physicalWidth;
    private int _physicalHeight;
    private volatile int _baseFps = 45;
    private volatile bool _dynamicResolutionEnabled = true;
    private StreamNetworkTier _networkTier = StreamNetworkTier.Lan;
    private volatile uint _linkRttMs;
    private ClientStreamQualityConfig _clientQuality = new();
    private volatile int _congestionLevel;
    private long _lastCongestionTickMs;
    private long _lastCongestionKeyframeTickMs;
    private volatile bool _streamPaused;
    private volatile bool _forceKeyframe = true;
    private volatile bool _reconfigRequested;

    public bool IsFloatingPopover => _isFloatingPopover;

    public void SetStreamPaused(bool paused)
    {
        bool wasPaused = _streamPaused;
        _streamPaused = paused;
        if (wasPaused && !paused)
            _forceKeyframe = true;
    }

    public uint LinkRttMs
    {
        get => _linkRttMs;
        set
        {
            static uint Bucket(uint ms) => ms >= 260 ? 4u : (ms >= 180 ? 3u : (ms >= 120 ? 2u : (ms >= 65 ? 1u : 0u)));
            uint prevBucket = Bucket(_linkRttMs);
            uint nextBucket = Bucket(value);
            _linkRttMs = value;
            if (prevBucket != nextBucket)
                _reconfigRequested = true;
        }
    }

    public ClientStreamQualityConfig ClientQuality
    {
        get => _clientQuality;
        set
        {
            if (_clientQuality != value)
            {
                _clientQuality = value;
                _reconfigRequested = true;
                _forceKeyframe = true;
            }
        }
    }

    public void HandleCongestion()
    {
        int maxLevel = _networkTier == StreamNetworkTier.WanRelay ? 3 : 2;
        if (!_isFloatingPopover && _congestionLevel < maxLevel)
        {
            _congestionLevel = Math.Min(maxLevel, _congestionLevel + 1);
            _reconfigRequested = true;
        }
        long now = Environment.TickCount64;
        Interlocked.Exchange(ref _lastCongestionTickMs, now);
        if (_networkTier == StreamNetworkTier.WanRelay)
        {
            // Coalesce recovery IDRs on TCP relay (at most 1 per 3s) to avoid IDR storms
            long prevKf = Interlocked.Read(ref _lastCongestionKeyframeTickMs);
            if (now - prevKf >= 3000)
            {
                Interlocked.Exchange(ref _lastCongestionKeyframeTickMs, now);
                _forceKeyframe = true;
            }
        }
        else
        {
            _forceKeyframe = true;
        }
    }

    public bool DynamicResolutionEnabled
    {
        get => _dynamicResolutionEnabled;
        set
        {
            if (_dynamicResolutionEnabled != value)
            {
                _dynamicResolutionEnabled = value;
                _reconfigRequested = true;
            }
        }
    }

    public StreamNetworkTier NetworkTier
    {
        get => _networkTier;
        set
        {
            if (_networkTier != value)
            {
                _networkTier = value;
                _reconfigRequested = true;
            }
        }
    }

    public void SetTargetFps(int fps)
    {
        int clamped = Math.Clamp(fps, 24, 60);
        if (_baseFps != clamped)
        {
            _baseFps = clamped;
            _reconfigRequested = true;
        }
    }

    public void RequestKeyframe() => _forceKeyframe = true;

    public void UpdateWindowLogicalSize(float logicalW, float logicalH, int physicalW = 0, int physicalH = 0)
    {
        lock (_sync)
        {
            bool logChanged = MathF.Abs(logicalW - _logicalWidth) > 2f || MathF.Abs(logicalH - _logicalHeight) > 2f;
            bool physChanged = physicalW >= 48 && physicalH >= 32 &&
                               (Math.Abs(physicalW - _physicalWidth) > 2 || Math.Abs(physicalH - _physicalHeight) > 2);
            if (logChanged || physChanged)
            {
                _logicalWidth = MathF.Max(48f, logicalW);
                _logicalHeight = MathF.Max(32f, logicalH);
                if (physicalW >= 48 && physicalH >= 32)
                {
                    _physicalWidth = physicalW;
                    _physicalHeight = physicalH;
                }
                _reconfigRequested = true;
            }
        }
    }

    public void StartWindowCapture(ShareableWindowItem item, int fps)
    {
        Stop();
        lock (_sync)
        {
            _targetHwnd = item.Hwnd;
            _targetWindowId = item.WindowId;
            _isFullDesktop = false;
            _isFloatingPopover = item.IsPopup;
            _logicalWidth = MathF.Max(48f, item.LogicalWidth);
            _logicalHeight = MathF.Max(32f, item.LogicalHeight);
            _physicalWidth = Math.Max(64, item.PhysicalBounds.Width);
            _physicalHeight = Math.Max(48, item.PhysicalBounds.Height);
            _baseFps = Math.Clamp(fps, 24, 60);
            _forceKeyframe = true;
            _reconfigRequested = false;

            _cts = new CancellationTokenSource();
            var token = _cts.Token;
            _loopTask = Task.Factory.StartNew(
                () => CaptureLoop(token),
                token,
                TaskCreationOptions.LongRunning,
                TaskScheduler.Default
            );
        }
    }

    public (int ScreenW, int ScreenH) StartDesktopCapture(uint windowId, int fps)
    {
        Stop();
        int screenW = Math.Max(640, Win32Interop.GetSystemMetrics(Win32Interop.SM_CXSCREEN));
        int screenH = Math.Max(480, Win32Interop.GetSystemMetrics(Win32Interop.SM_CYSCREEN));
        double dpiScale = Win32Interop.GetDpiScale(IntPtr.Zero);
        if (dpiScale <= 0.1) dpiScale = 1.0;

        lock (_sync)
        {
            _targetHwnd = IntPtr.Zero;
            _targetWindowId = windowId;
            _isFullDesktop = true;
            _isFloatingPopover = false;
            _physicalWidth = screenW;
            _physicalHeight = screenH;
            _logicalWidth = (float)(screenW / dpiScale);
            _logicalHeight = (float)(screenH / dpiScale);
            _baseFps = Math.Clamp(fps, 24, 60);
            _forceKeyframe = true;
            _reconfigRequested = false;

            _cts = new CancellationTokenSource();
            var token = _cts.Token;
            _loopTask = Task.Factory.StartNew(
                () => CaptureLoop(token),
                token,
                TaskCreationOptions.LongRunning,
                TaskScheduler.Default
            );
        }

        return ((int)_logicalWidth, (int)_logicalHeight);
    }

    public void Stop()
    {
        CancellationTokenSource? cts;
        Task? task;
        lock (_sync)
        {
            cts = _cts;
            task = _loopTask;
            _cts = null;
            _loopTask = null;
        }
        if (cts != null)
        {
            cts.Cancel();
            try { task?.Wait(TimeSpan.FromMilliseconds(800)); }
            catch { }
            cts.Dispose();
        }
    }

    public void Dispose() => Stop();

    private (int EncW, int EncH, ushort ReportedW, ushort ReportedH) ComputeDimensions(
        float logW,
        float logH,
        int physW,
        int physH,
        StreamNetworkTier tier,
        bool dynRes,
        uint rttMs,
        int congLevel,
        ClientStreamQualityConfig q
    )
    {
        int reportedW = Math.Max(2, ((int)MathF.Round(logW * 2.0f)) & ~1);
        int reportedH = Math.Max(2, ((int)MathF.Round(logH * 2.0f)) & ~1);

        int nativeW = Math.Max(64, (physW > 0 ? physW : (int)MathF.Round(logW)) & ~1);
        int nativeH = Math.Max(64, (physH > 0 ? physH : (int)MathF.Round(logH)) & ~1);

        int encW = nativeW;
        int encH = nativeH;

        if (_isFloatingPopover)
        {
            if (encW < 128 || encH < 128)
            {
                float popScale = MathF.Max(128f / encW, 128f / encH);
                encW = Math.Max(128, ((int)MathF.Ceiling(encW * popScale)) & ~1);
                encH = Math.Max(128, ((int)MathF.Ceiling(encH * popScale)) & ~1);
            }
        }
        else
        {
            float targetMaxPx = dynRes
                ? tier switch
                {
                    StreamNetworkTier.Lan => 3200f,
                    StreamNetworkTier.WanDirect => (rttMs >= 140 || congLevel >= 2) ? 1280f : ((rttMs >= 65 || congLevel == 1) ? 1600f : 2560f),
                    StreamNetworkTier.WanRelay => (rttMs >= 260 || congLevel >= 2) ? 1280f : ((rttMs >= 160 || congLevel == 1) ? 1600f : 1920f),
                    _ => 2560f
                }
                : tier switch
                {
                    StreamNetworkTier.WanRelay => 2560f,
                    _ => 3840f
                };

            targetMaxPx = q.Mode switch
            {
                1 => MathF.Max(targetMaxPx, tier == StreamNetworkTier.Lan ? 3200f : 2560f),
                2 => MathF.Min(targetMaxPx, 1920f),
                3 => MathF.Min(targetMaxPx, 1280f),
                4 => MathF.Min(targetMaxPx, 960f),
                _ => congLevel >= 2 ? MathF.Min(targetMaxPx, 1280f) : (congLevel == 1 ? MathF.Min(targetMaxPx, 1600f) : targetMaxPx)
            };

            if (q.MaxLongEdge > 0)
                targetMaxPx = MathF.Min(targetMaxPx, Math.Max(640, q.MaxLongEdge));

            float maxPhysEdge = MathF.Max(1f, Math.Max(nativeW, nativeH));
            if (maxPhysEdge > targetMaxPx)
            {
                float scale = targetMaxPx / maxPhysEdge;
                encW = Math.Max(64, ((int)MathF.Round(nativeW * scale)) & ~1);
                encH = Math.Max(64, ((int)MathF.Round(nativeH * scale)) & ~1);
            }
        }

        return (encW, encH, (ushort)Math.Min(65534, reportedW), (ushort)Math.Min(65534, reportedH));
    }

    private static int EffectiveFps(int baseFps, StreamNetworkTier tier, uint rttMs, int congLevel, ClientStreamQualityConfig q)
    {
        int cap = tier switch
        {
            StreamNetworkTier.Lan => Math.Clamp(baseFps, 20, 60),
            StreamNetworkTier.WanDirect => Math.Clamp(baseFps, 20, (rttMs >= 95 || congLevel >= 1) ? 30 : 45),
            StreamNetworkTier.WanRelay => Math.Min((rttMs >= 250 || congLevel >= 2) ? 18 : ((rttMs >= 160 || congLevel >= 1) ? 20 : 24), Math.Max(15, baseFps)),
            _ => 45
        };
        cap = q.Mode switch
        {
            1 => Math.Min(cap, 60),
            2 => Math.Min(cap, 45),
            3 => Math.Min(cap, 30),
            4 => Math.Min(cap, 24),
            _ => congLevel >= 2 ? Math.Min(cap, 24) : cap
        };
        if (q.MaxFps > 0)
            cap = Math.Min(cap, Math.Max(15, q.MaxFps));
        return Math.Max(15, cap);
    }

    private static int ComputeBitrate(int width, int height, int fps, StreamNetworkTier tier, uint rttMs, int congLevel, ClientStreamQualityConfig q)
    {
        long pixels = (long)width * height;
        double fpsFactor = 0.25 + 0.75 * (Math.Clamp(fps, 20, 60) / 60.0);
        int bps = tier switch
        {
            StreamNetworkTier.Lan => Math.Max(4_000_000, (int)(Math.Min(16_000_000L, Math.Max(6_000_000L, (long)(pixels * 4.2))) * fpsFactor)),
            StreamNetworkTier.WanDirect => Math.Max(1_800_000, (int)(Math.Min(6_500_000L, Math.Max(2_400_000L, (long)(pixels * 2.1))) * fpsFactor)),
            StreamNetworkTier.WanRelay => (int)Math.Clamp((long)(pixels * 2.1), 1_200_000L, 4_900_000L),
            _ => 6_000_000
        };
        bps = q.Mode switch
        {
            1 => Math.Min(
                tier switch
                {
                    StreamNetworkTier.Lan => 16_000_000,
                    StreamNetworkTier.WanDirect => 10_000_000,
                    _ => 4_900_000
                },
                Math.Max(bps, (int)(pixels * (tier == StreamNetworkTier.Lan ? 4.2 : 2.3) * fpsFactor))
            ),
            2 => Math.Min(bps, Math.Min(3_600_000, Math.Max(1_200_000, (int)(pixels * 1.85 * fpsFactor)))),
            3 => Math.Min(bps, Math.Min(1_750_000, Math.Max(750_000, (int)(pixels * 1.25 * fpsFactor)))),
            4 => Math.Min(bps, Math.Min(920_000, Math.Max(450_000, (int)(pixels * 0.90 * fpsFactor)))),
            _ => tier == StreamNetworkTier.WanRelay
                ? (rttMs >= 260 ? Math.Min(bps, 900_000)
                    : (rttMs >= 180 ? Math.Min(bps, 1_800_000)
                        : (rttMs >= 120 ? Math.Min(bps, 3_000_000) : Math.Min(bps, 4_900_000))))
                : (rttMs >= 160 ? Math.Min(bps, 1_800_000) : bps)
        };
        if (congLevel == 1) bps = (int)(bps * 0.78);
        else if (congLevel == 2) bps = (int)(bps * 0.58);
        else if (congLevel >= 3) bps = (int)(bps * 0.42);
        if (q.MaxBitrateKbps > 0)
            bps = Math.Min(bps, Math.Max(350_000, q.MaxBitrateKbps * 1000));
        return Math.Max(tier == StreamNetworkTier.WanRelay ? 280_000 : 350_000, bps);
    }

    private void CaptureLoop(CancellationToken ct)
    {
        OpenUUNativeMethods.openuu_media_startup();

        IntPtr encoder = IntPtr.Zero;
        IntPtr dxgiCap = IntPtr.Zero;
        byte actualCodec = 1;
        int activeEncW = 0;
        int activeEncH = 0;
        int activeFps = 30;
        ushort reportedW = 0;
        ushort reportedH = 0;

        byte[] bgraBuf = Array.Empty<byte>();
        byte[] annexBBuf = new byte[8 * 1024 * 1024]; // 8 MiB max single compressed frame
        ulong lastHash = 0;
        long sentFramesAfterStart = 0;
        var sw = Stopwatch.StartNew();
        long lastSentTickMs = 0;
        long lastSecureDeskWarnMs = -60_000;
        bool wasCaptureBlocked = false;
        bool needsIdleRefine = false;

        try
        {
            if (_isFullDesktop)
            {
                dxgiCap = OpenUUNativeMethods.openuu_dxgi_capturer_create(out int scrW, out int scrH);
                if (scrW > 0 && scrH > 0)
                {
                    double dpi = Win32Interop.GetDpiScale(IntPtr.Zero);
                    if (dpi <= 0.1) dpi = 1.0;
                    lock (_sync)
                    {
                        _physicalWidth = scrW;
                        _physicalHeight = scrH;
                        _logicalWidth = (float)(scrW / dpi);
                        _logicalHeight = (float)(scrH / dpi);
                    }
                }
            }

            while (!ct.IsCancellationRequested)
            {
                if (_streamPaused)
                {
                    Thread.Sleep(35);
                    continue;
                }
                long frameStartMs = sw.ElapsedMilliseconds;

                if (!_isFullDesktop && _targetHwnd != IntPtr.Zero)
                {
                    if (!Win32Interop.IsWindow(_targetHwnd))
                        break;

                    if (!Win32Interop.IsIconic(_targetHwnd))
                    {
                        var vis = Win32Interop.GetVisibleWindowBounds(_targetHwnd);
                        double scale = Win32Interop.GetDpiScale(_targetHwnd);
                        float curLogW = (float)(vis.Width / scale);
                        float curLogH = (float)(vis.Height / scale);
                        if (curLogW >= 44f && curLogH >= 28f && vis.Width >= 48 && vis.Height >= 32)
                        {
                            lock (_sync)
                            {
                                if (MathF.Abs(curLogW - _logicalWidth) > 2f ||
                                    MathF.Abs(curLogH - _logicalHeight) > 2f ||
                                    Math.Abs(vis.Width - _physicalWidth) > 2 ||
                                    Math.Abs(vis.Height - _physicalHeight) > 2)
                                {
                                    _logicalWidth = curLogW;
                                    _logicalHeight = curLogH;
                                    _physicalWidth = vis.Width;
                                    _physicalHeight = vis.Height;
                                    _reconfigRequested = true;
                                }
                            }
                        }
                    }
                }

                float snapLogW, snapLogH;
                int snapPhysW, snapPhysH;
                lock (_sync)
                {
                    snapLogW = _logicalWidth;
                    snapLogH = _logicalHeight;
                    snapPhysW = _physicalWidth;
                    snapPhysH = _physicalHeight;
                }
                long decayMs = _networkTier == StreamNetworkTier.WanRelay ? 10_000 : 8_000;
                if (_congestionLevel > 0 && Environment.TickCount64 - Interlocked.Read(ref _lastCongestionTickMs) >= decayMs)
                {
                    _congestionLevel = Math.Max(0, _congestionLevel - 1);
                    Interlocked.Exchange(ref _lastCongestionTickMs, Environment.TickCount64);
                    _reconfigRequested = true;
                }

                var tier = _networkTier;
                uint rtt = _linkRttMs;
                int cong = _congestionLevel;
                var q = _clientQuality;
                int effFps = EffectiveFps(_baseFps, tier, rtt, cong, q);
                var dims = ComputeDimensions(snapLogW, snapLogH, snapPhysW, snapPhysH, tier, _dynamicResolutionEnabled, rtt, cong, q);

                if (encoder == IntPtr.Zero || _reconfigRequested || dims.EncW != activeEncW || dims.EncH != activeEncH || effFps != activeFps)
                {
                    _reconfigRequested = false;
                    if (encoder != IntPtr.Zero)
                    {
                        OpenUUNativeMethods.openuu_encoder_destroy(encoder);
                        encoder = IntPtr.Zero;
                    }
                    activeEncW = dims.EncW;
                    activeEncH = dims.EncH;
                    activeFps = effFps;
                    reportedW = dims.ReportedW;
                    reportedH = dims.ReportedH;

                    int bitrate = ComputeBitrate(activeEncW, activeEncH, activeFps, tier, rtt, cong, q);
                    bool wantHevc = !q.HevcUnsupported && !_isFloatingPopover && (tier.PrefersHevc() || q.PreferHevc || q.Mode is 3 or 4);
                    byte preferredCodec = wantHevc ? (byte)2 : (byte)1;
                    encoder = OpenUUNativeMethods.openuu_encoder_create(
                        activeEncW,
                        activeEncH,
                        activeFps,
                        bitrate,
                        preferredCodec,
                        out actualCodec,
                        out _
                    );
                    if (encoder == IntPtr.Zero)
                    {
                        OpenUULogger.Shared.Warn("CAPTURE", $"encoder_create failed win={_targetWindowId} {activeEncW}x{activeEncH}@{activeFps}");
                        Thread.Sleep(100);
                        continue;
                    }

                    int neededBgra = activeEncW * activeEncH * 4;
                    if (bgraBuf.Length < neededBgra)
                        bgraBuf = new byte[neededBgra];

                    _forceKeyframe = true;
                    lastHash = 0;
                    sentFramesAfterStart = 0;
                }

                bool wantForceIdr = _forceKeyframe;
                if (wantForceIdr)
                    sentFramesAfterStart = 0;
                int capRc;
                ulong curHash = 0;

                fixed (byte* pBgra = bgraBuf)
                {
                    if (_isFullDesktop)
                    {
                        capRc = OpenUUNativeMethods.openuu_dxgi_capturer_grab_bgra(
                            dxgiCap,
                            activeEncW,
                            activeEncH,
                            pBgra,
                            activeEncW * 4,
                            out curHash
                        );
                    }
                    else
                    {
                        capRc = OpenUUNativeMethods.openuu_capture_hwnd_bgra(
                            _targetHwnd,
                            activeEncW,
                            activeEncH,
                            pBgra,
                            activeEncW * 4,
                            out curHash
                        );
                    }
                }

                // Handle Secure Desktop (Winlogon / UAC) access denied cleanly when running without SYSTEM service:
                // never encode/transmit an all-black frame, and immediately recover once unlocked.
                if (capRc == -10)
                {
                    wasCaptureBlocked = true;
                    if (frameStartMs - lastSecureDeskWarnMs >= 8000)
                    {
                        lastSecureDeskWarnMs = frameStartMs;
                        OpenUULogger.Shared.Warn("CAPTURE", "Secure desktop (Winlogon/UAC) blocked desktop capture; install OpenUU Windows Service for lock-screen unlock support");
                        OnSecureDesktopBlocked?.Invoke();
                    }
                    ct.WaitHandle.WaitOne(120);
                    continue;
                }
                if (capRc < 0)
                {
                    wasCaptureBlocked = true;
                    ct.WaitHandle.WaitOne(50);
                    continue;
                }
                if (wasCaptureBlocked && capRc == 1)
                {
                    wasCaptureBlocked = false;
                    wantForceIdr = true;
                    lastHash = 0;
                }

                // Always emit an initial burst of 14 frames on stream start / keyframe request so any H.264/HEVC
                // decoder DPB flushes immediately even on static windows, followed by a fast 140ms post-scroll
                // quality refinement P-frame and lightweight 250ms keep-fresh (~30B).
                bool isSameContent = (capRc == 0 || (capRc == 1 && curHash != 0 && curHash == lastHash));
                bool isInitialWarmup = sentFramesAfterStart < 14;
                int idleHoldMs = needsIdleRefine ? 140 : 250;
                bool isUnchanged = !wantForceIdr &&
                                   !isInitialWarmup &&
                                   isSameContent &&
                                   (frameStartMs - lastSentTickMs < idleHoldMs);

                // Note: If DXGI AcquireNextFrame returned 0 (desktop unchanged) during initial warmup or keep-fresh,
                // bgraBuf already holds the latest valid desktop frame from Frame #0, so allow encoding that tiny skip P-frame!
                bool hasValidPixels = capRc == 1 || (capRc == 0 && sentFramesAfterStart > 0);
                if (hasValidPixels && !isUnchanged)
                {
                    if (wantForceIdr)
                    {
                        _forceKeyframe = false;
                        OpenUUNativeMethods.openuu_encoder_force_keyframe(encoder);
                    }

                    ulong ptsUs = (ulong)(sw.Elapsed.TotalMicroseconds);
                    int encodedBytes;
                    byte isKey;
                    fixed (byte* pBgra = bgraBuf)
                    fixed (byte* pOut = annexBBuf)
                    {
                        encodedBytes = OpenUUNativeMethods.openuu_encoder_encode_bgra(
                            encoder,
                            pBgra,
                            activeEncW * 4,
                            ptsUs,
                            pOut,
                            annexBBuf.Length,
                            out isKey
                        );
                    }

                    if (encodedBytes > 0)
                    {
                        if (isSameContent)
                        {
                            needsIdleRefine = false;
                        }
                        else
                        {
                            needsIdleRefine = true;
                            if (capRc == 1)
                                lastHash = curHash;
                        }
                        sentFramesAfterStart++;
                        if (sentFramesAfterStart == 1)
                        {
                            OpenUULogger.Shared.Debug("CAPTURE", $"first_frame win={_targetWindowId} {activeEncW}x{activeEncH} bytes={encodedBytes}");
                        }
                        lastSentTickMs = frameStartMs;
                        byte flags = isKey != 0 ? (byte)0x01 : (byte)0x00;
                        OnEncodedFrame?.Invoke(
                            actualCodec,
                            flags,
                            _targetWindowId,
                            ptsUs,
                            reportedW,
                            reportedH,
                            annexBBuf.AsSpan(0, encodedBytes)
                        );
                    }
                }

                int intervalMs = Math.Max(15, 1000 / Math.Max(1, activeFps));
                int elapsedMs = (int)(sw.ElapsedMilliseconds - frameStartMs);
                int sleepMs = intervalMs - elapsedMs;
                if (sleepMs > 1)
                {
                    ct.WaitHandle.WaitOne(sleepMs);
                }
            }
        }
        catch (Exception ex)
        {
            OpenUULogger.Shared.Error("CAPTURE", $"CaptureLoop exception win={_targetWindowId}: {ex}");
        }
        finally
        {
            if (encoder != IntPtr.Zero)
                OpenUUNativeMethods.openuu_encoder_destroy(encoder);
            if (dxgiCap != IntPtr.Zero)
                OpenUUNativeMethods.openuu_dxgi_capturer_destroy(dxgiCap);
        }
    }
}
