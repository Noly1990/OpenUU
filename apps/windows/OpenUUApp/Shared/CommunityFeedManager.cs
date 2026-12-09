using System.IO;
using System.Net.Http;
using System.Text.Json;
using System.Text.Json.Serialization;

namespace OpenUU.Shared;

public sealed class CommunityFeedResponse
{
    [JsonPropertyName("schema_version")]
    public int SchemaVersion { get; set; } = 1;

    [JsonPropertyName("source")]
    public string? Source { get; set; }

    [JsonPropertyName("requested_lang")]
    public string RequestedLang { get; set; } = "en";

    [JsonPropertyName("resolved_lang")]
    public string ResolvedLang { get; set; } = "en";

    [JsonPropertyName("refresh_interval_sec")]
    public int RefreshIntervalSec { get; set; } = 1800;

    [JsonPropertyName("updated_at")]
    public string UpdatedAt { get; set; } = "";

    [JsonPropertyName("group_chat")]
    public GroupChatConfig GroupChat { get; set; } = new();

    [JsonPropertyName("announcements")]
    public AnnouncementsConfig Announcements { get; set; } = new();
}

public sealed class GroupChatConfig
{
    [JsonPropertyName("enabled")]
    public bool Enabled { get; set; }

    [JsonPropertyName("entry_title")]
    public string EntryTitle { get; set; } = "";

    [JsonPropertyName("entry_subtitle")]
    public string EntrySubtitle { get; set; } = "";

    [JsonPropertyName("entry_image_url")]
    public string? EntryImageUrl { get; set; }

    [JsonPropertyName("modal_title")]
    public string ModalTitle { get; set; } = "";

    [JsonPropertyName("modal_subtitle")]
    public string ModalSubtitle { get; set; } = "";

    [JsonPropertyName("tabs")]
    public List<GroupChatTab> Tabs { get; set; } = new();
}

public sealed class GroupChatTab
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = "";

    [JsonPropertyName("label")]
    public string Label { get; set; } = "";

    [JsonPropertyName("title")]
    public string Title { get; set; } = "";

    [JsonPropertyName("description")]
    public string Description { get; set; } = "";

    [JsonPropertyName("image_url")]
    public string? ImageUrl { get; set; }

    [JsonPropertyName("copy_label")]
    public string? CopyLabel { get; set; }

    [JsonPropertyName("copy_value")]
    public string? CopyValue { get; set; }

    [JsonPropertyName("action_label")]
    public string? ActionLabel { get; set; }

    [JsonPropertyName("action_url")]
    public string? ActionUrl { get; set; }
}

public sealed class AnnouncementsConfig
{
    [JsonPropertyName("enabled")]
    public bool Enabled { get; set; }

    [JsonPropertyName("entry_title")]
    public string EntryTitle { get; set; } = "";

    [JsonPropertyName("entry_image_url")]
    public string? EntryImageUrl { get; set; }

    [JsonPropertyName("items")]
    public List<AnnouncementItem> Items { get; set; } = new();
}

public sealed class AnnouncementItem
{
    [JsonPropertyName("id")]
    public string Id { get; set; } = "";

    [JsonPropertyName("title")]
    public string Title { get; set; } = "";

    [JsonPropertyName("summary")]
    public string Summary { get; set; } = "";

    [JsonPropertyName("body")]
    public string Body { get; set; } = "";

    [JsonPropertyName("image_url")]
    public string? ImageUrl { get; set; }

    [JsonPropertyName("link_label")]
    public string? LinkLabel { get; set; }

    [JsonPropertyName("link_url")]
    public string? LinkUrl { get; set; }

    [JsonPropertyName("published_at")]
    public string PublishedAt { get; set; } = "";

    [JsonPropertyName("pinned")]
    public bool Pinned { get; set; }
}

public sealed class CommunityFeedManager : ObservableBase, IDisposable
{
    public const int DefaultRefreshIntervalSec = 30 * 60; // 30 minutes
    private const int MaxPersistedReadIds = 200;

    private static readonly HttpClient SharedHttp = new()
    {
        Timeout = TimeSpan.FromSeconds(12)
    };

    private static readonly JsonSerializerOptions JsonOpts = new()
    {
        PropertyNameCaseInsensitive = true
    };

    private readonly HashSet<string> _readAnnouncementIds = new(StringComparer.Ordinal);
    private readonly object _stateLock = new();
    private CancellationTokenSource? _loopCts;
    private int _isRefreshing;
    private string _activeLangCode = ResolveCurrentLangCode();

    public Func<string>? CoordUrlProvider { get; set; }
    public Action<List<string>>? OnReadIdsChanged { get; set; }
    public event Action? FeedUpdated;

    private CommunityFeedResponse? _feed;
    public CommunityFeedResponse? Feed
    {
        get => _feed;
        private set
        {
            if (SetField(ref _feed, value))
            {
                OnPropertyChanged(nameof(HasUnreadAnnouncement));
                OnPropertyChanged(nameof(UnreadAnnouncementCount));
                OnPropertyChanged(nameof(LatestAnnouncement));
            }
        }
    }

    private bool _isLoading;
    public bool IsLoading
    {
        get => _isLoading;
        private set => SetField(ref _isLoading, value);
    }

    private string? _lastError;
    public string? LastError
    {
        get => _lastError;
        private set => SetField(ref _lastError, value);
    }

    public int EffectiveRefreshIntervalSec =>
        Math.Max(300, _feed?.RefreshIntervalSec ?? DefaultRefreshIntervalSec);

    public IReadOnlyList<AnnouncementItem> Announcements =>
        _feed?.Announcements?.Enabled == true ? _feed.Announcements.Items : Array.Empty<AnnouncementItem>();

    public AnnouncementItem? LatestAnnouncement =>
        Announcements.Count > 0 ? Announcements[0] : null;

    public int UnreadAnnouncementCount
    {
        get
        {
            var items = Announcements;
            if (items.Count == 0) return 0;
            lock (_stateLock)
            {
                int count = 0;
                foreach (var item in items)
                {
                    if (!string.IsNullOrEmpty(item.Id) && !_readAnnouncementIds.Contains(item.Id))
                        count++;
                }
                return count;
            }
        }
    }

    public bool HasUnreadAnnouncement => UnreadAnnouncementCount > 0;

    public CommunityFeedManager()
    {
        L10n.LanguageChanged += OnLanguageChanged;
    }

    public void LoadReadIds(IEnumerable<string>? savedIds)
    {
        if (savedIds == null) return;
        lock (_stateLock)
        {
            _readAnnouncementIds.Clear();
            foreach (var id in savedIds)
            {
                if (!string.IsNullOrWhiteSpace(id))
                    _readAnnouncementIds.Add(id.Trim());
            }
        }
        NotifyUpdated();
    }

    public bool IsUnread(AnnouncementItem item)
    {
        if (string.IsNullOrEmpty(item.Id)) return false;
        lock (_stateLock)
        {
            return !_readAnnouncementIds.Contains(item.Id);
        }
    }

    public void MarkAsRead(string id)
    {
        if (string.IsNullOrWhiteSpace(id)) return;
        List<string>? snapshot = null;
        lock (_stateLock)
        {
            if (_readAnnouncementIds.Add(id.Trim()))
            {
                snapshot = _readAnnouncementIds.Take(MaxPersistedReadIds).ToList();
            }
        }
        if (snapshot != null)
        {
            OnReadIdsChanged?.Invoke(snapshot);
            NotifyUpdated();
        }
    }

    public void MarkAllAsRead()
    {
        var items = Announcements;
        if (items.Count == 0) return;
        List<string>? snapshot = null;
        lock (_stateLock)
        {
            bool changed = false;
            foreach (var item in items)
            {
                if (!string.IsNullOrWhiteSpace(item.Id) && _readAnnouncementIds.Add(item.Id.Trim()))
                    changed = true;
            }
            if (changed)
                snapshot = _readAnnouncementIds.Take(MaxPersistedReadIds).ToList();
        }
        if (snapshot != null)
        {
            OnReadIdsChanged?.Invoke(snapshot);
            NotifyUpdated();
        }
    }

    /// <summary>
    /// Starts the per-launch relative 30-minute refresh countdown.
    /// Each client counts down from its own launch time (with a small random startup delay),
    /// ensuring global clients do not refresh at the exact same wall-clock second.
    /// </summary>
    public void StartScheduledRefresh()
    {
        _loopCts?.Cancel();
        _loopCts?.Dispose();
        _loopCts = new CancellationTokenSource();
        var ct = _loopCts.Token;

        _ = Task.Run(async () =>
        {
            try
            {
                int startupDelayMs = Random.Shared.Next(1500, 4500);
                await Task.Delay(startupDelayMs, ct).ConfigureAwait(false);
                await RefreshAsync(force: false, ct).ConfigureAwait(false);

                while (!ct.IsCancellationRequested)
                {
                    await Task.Delay(TimeSpan.FromSeconds(EffectiveRefreshIntervalSec), ct).ConfigureAwait(false);
                    await RefreshAsync(force: false, ct).ConfigureAwait(false);
                }
            }
            catch (OperationCanceledException)
            {
                // Normal shutdown
            }
        }, ct);
    }

    public async Task RefreshAsync(bool force = false, CancellationToken ct = default)
    {
        if (Interlocked.CompareExchange(ref _isRefreshing, 1, 0) != 0)
            return;

        string lang = ResolveCurrentLangCode();
        _activeLangCode = lang;

        string coordBase = (CoordUrlProvider?.Invoke() ?? "https://openuu.1kb.ren").Trim().TrimEnd('/');
        if (string.IsNullOrEmpty(coordBase)) coordBase = "https://openuu.1kb.ren";

        string url = $"{coordBase}/v1/community?lang={Uri.EscapeDataString(lang)}";
        if (force) url += "&refresh=1";

        DispatchUi(() =>
        {
            IsLoading = true;
            LastError = null;
        });

        try
        {
            using var req = new HttpRequestMessage(HttpMethod.Get, url);
            req.Headers.TryAddWithoutValidation("Accept", "application/json");
            using var resp = await SharedHttp.SendAsync(req, ct).ConfigureAwait(false);
            if (!resp.IsSuccessStatusCode)
            {
                string err = $"HTTP {(int)resp.StatusCode}";
                OpenUULogger.Shared.Warn("COMMUNITY", $"feed fetch failed status={(int)resp.StatusCode} url={url}");
                DispatchUi(() => LastError = err);
                return;
            }

            string json = await resp.Content.ReadAsStringAsync(ct).ConfigureAwait(false);
            var decoded = JsonSerializer.Deserialize<CommunityFeedResponse>(json, JsonOpts);
            if (decoded == null) return;

            OpenUULogger.Shared.Debug(
                "COMMUNITY",
                $"feed refreshed lang={decoded.ResolvedLang} tabs={decoded.GroupChat.Tabs.Count} announcements={decoded.Announcements.Items.Count}"
            );

            DispatchUi(() =>
            {
                Feed = decoded;
                FeedUpdated?.Invoke();
            });
        }
        catch (OperationCanceledException)
        {
            // Ignored
        }
        catch (Exception ex)
        {
            OpenUULogger.Shared.Warn("COMMUNITY", $"feed fetch error: {ex.Message}");
            DispatchUi(() => LastError = ex.Message);
        }
        finally
        {
            Interlocked.Exchange(ref _isRefreshing, 0);
            DispatchUi(() => IsLoading = false);
        }
    }

    public static async Task<byte[]?> FetchImageBytesAsync(string url, CancellationToken ct = default)
    {
        if (string.IsNullOrWhiteSpace(url)) return null;
        try
        {
            using var req = new HttpRequestMessage(HttpMethod.Get, url);
            req.Headers.TryAddWithoutValidation("Accept", "image/*");
            using var resp = await SharedHttp.SendAsync(req, ct).ConfigureAwait(false);
            if (!resp.IsSuccessStatusCode) return null;
            return await resp.Content.ReadAsByteArrayAsync(ct).ConfigureAwait(false);
        }
        catch
        {
            return null;
        }
    }

    private void OnLanguageChanged()
    {
        string newLang = ResolveCurrentLangCode();
        if (!string.Equals(newLang, _activeLangCode, StringComparison.OrdinalIgnoreCase))
        {
            _activeLangCode = newLang;
            _ = RefreshAsync(force: false);
        }
    }

    private void NotifyUpdated()
    {
        DispatchUi(() =>
        {
            OnPropertyChanged(nameof(HasUnreadAnnouncement));
            OnPropertyChanged(nameof(UnreadAnnouncementCount));
            OnPropertyChanged(nameof(LatestAnnouncement));
            FeedUpdated?.Invoke();
        });
    }

    private static void DispatchUi(Action action)
    {
        var disp = System.Windows.Application.Current?.Dispatcher;
        if (disp != null && !disp.CheckAccess())
            disp.BeginInvoke(action);
        else
            action();
    }

    public static string ResolveCurrentLangCode() => L10n.Current switch
    {
        ResolvedLanguage.ZhHans => "zh-Hans",
        ResolvedLanguage.ZhHant => "zh-Hant",
        ResolvedLanguage.En => "en",
        ResolvedLanguage.Ja => "ja",
        ResolvedLanguage.Ko => "ko",
        ResolvedLanguage.De => "de",
        ResolvedLanguage.Es => "es",
        ResolvedLanguage.Fr => "fr",
        ResolvedLanguage.PtBr => "pt-BR",
        ResolvedLanguage.Ru => "ru",
        _ => "en"
    };

    public void Dispose()
    {
        L10n.LanguageChanged -= OnLanguageChanged;
        _loopCts?.Cancel();
        _loopCts?.Dispose();
        _loopCts = null;
    }
}
