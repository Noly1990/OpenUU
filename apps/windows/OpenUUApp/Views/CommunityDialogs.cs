using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Windows;
using System.Windows.Controls;
using System.Windows.Input;
using System.Windows.Interop;
using System.Windows.Media;
using System.Windows.Media.Imaging;
using System.Windows.Shapes;
using System.Windows.Shell;

namespace OpenUU.Views;

using OpenUU.Shared;

internal static class CommunityImageHelper
{
    public static async Task LoadIntoImageAsync(
        System.Windows.Controls.Image target,
        TextBlock placeholder,
        string? url,
        CancellationToken ct)
    {
        target.Source = null;
        target.Visibility = Visibility.Collapsed;
        placeholder.Visibility = Visibility.Visible;
        placeholder.Text = L10n.T("community.loading");

        if (string.IsNullOrWhiteSpace(url))
        {
            placeholder.Text = L10n.T("community.image_unavailable");
            return;
        }

        byte[]? bytes = await CommunityFeedManager.FetchImageBytesAsync(url, ct).ConfigureAwait(true);
        if (ct.IsCancellationRequested) return;

        if (bytes == null || bytes.Length == 0)
        {
            placeholder.Text = L10n.T("community.image_unavailable");
            return;
        }

        try
        {
            using var ms = new MemoryStream(bytes);
            var bmp = new BitmapImage();
            bmp.BeginInit();
            bmp.CacheOption = BitmapCacheOption.OnLoad;
            bmp.StreamSource = ms;
            bmp.EndInit();
            bmp.Freeze();

            target.Source = bmp;
            target.Visibility = Visibility.Visible;
            placeholder.Visibility = Visibility.Collapsed;
        }
        catch
        {
            placeholder.Text = L10n.T("community.image_unavailable");
        }
    }

    public static void OpenExternalUrl(string? url)
    {
        if (string.IsNullOrWhiteSpace(url)) return;
        try
        {
            Process.Start(new ProcessStartInfo(url) { UseShellExecute = true });
        }
        catch
        {
            // Ignore malformed URLs
        }
    }

    public static string FormatShortDate(string? raw)
    {
        if (string.IsNullOrWhiteSpace(raw)) return "";
        if (DateTimeOffset.TryParse(raw.Trim(), CultureInfo.InvariantCulture, DateTimeStyles.AssumeUniversal, out var dto))
            return dto.ToLocalTime().ToString("yyyy-MM-dd", CultureInfo.InvariantCulture);
        string t = raw.Trim();
        return t.Length >= 10 ? t[..10] : t;
    }
}

public sealed class GroupChatDialog : Window
{
    private readonly CommunityFeedManager _manager;
    private readonly TextBlock _titleText;
    private readonly TextBlock _subtitleText;
    private readonly StackPanel _tabStrip;
    private readonly Border _imageCard;
    private readonly System.Windows.Controls.Image _qrImage;
    private readonly TextBlock _imagePlaceholder;
    private readonly TextBlock _tabTitleText;
    private readonly TextBlock _tabDescText;
    private readonly Border _copyRow;
    private readonly TextBlock _copyLabelText;
    private readonly TextBlock _copyValueText;
    private readonly System.Windows.Controls.Button _copyBtn;
    private readonly System.Windows.Controls.Button _actionBtn;
    private readonly TextBlock _emptyText;
    private readonly ScrollViewer _contentScroll;

    private string _selectedTabId = "";
    private string? _activeCopyValue;
    private string? _activeActionUrl;
    private CancellationTokenSource? _imgCts;

    public GroupChatDialog(CommunityFeedManager manager)
    {
        _manager = manager;
        Title = L10n.T("community.join_group_title");
        Width = 460;
        Height = 500;
        MinWidth = 420;
        MinHeight = 440;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        WindowStyle = WindowStyle.None;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        UseLayoutRounding = true;
        SnapsToDevicePixels = true;
        Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("CardBg");

        WindowChrome.SetWindowChrome(this, new WindowChrome
        {
            CaptionHeight = 0,
            ResizeBorderThickness = new Thickness(0),
            GlassFrameThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            UseAeroCaptionButtons = false
        });

        SourceInitialized += (_, _) =>
        {
            IntPtr hwnd = new WindowInteropHelper(this).Handle;
            int roundPref = Win32Interop.DWMWCP_ROUND;
            Win32Interop.DwmSetWindowAttribute(hwnd, Win32Interop.DWMWA_WINDOW_CORNER_PREFERENCE, ref roundPref, sizeof(int));
        };

        var root = new Grid();
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1) });
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });

        // Header
        var header = new Grid
        {
            Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(248, 250, 252))
        };
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        header.MouseLeftButtonDown += (_, e) =>
        {
            if (e.ButtonState == MouseButtonState.Pressed)
            {
                try { DragMove(); } catch { }
            }
        };

        var titleStack = new StackPanel { Margin = new Thickness(20, 14, 12, 12) };
        _titleText = new TextBlock
        {
            FontSize = 15.5,
            FontWeight = FontWeights.Bold,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary")
        };
        _subtitleText = new TextBlock
        {
            FontSize = 11.5,
            Margin = new Thickness(0, 2, 0, 0),
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        titleStack.Children.Add(_titleText);
        titleStack.Children.Add(_subtitleText);
        Grid.SetColumn(titleStack, 0);
        header.Children.Add(titleStack);

        var headerBtns = new StackPanel
        {
            Orientation = System.Windows.Controls.Orientation.Horizontal,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 14, 0)
        };
        var refreshBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("community.refresh"),
            Padding = new Thickness(10, 4, 10, 4),
            Margin = new Thickness(0, 0, 6, 0),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        refreshBtn.Click += async (_, _) => await _manager.RefreshAsync(force: true);
        var closeBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("btn.close"),
            Padding = new Thickness(10, 4, 10, 4),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        closeBtn.Click += (_, _) => Close();
        headerBtns.Children.Add(refreshBtn);
        headerBtns.Children.Add(closeBtn);
        Grid.SetColumn(headerBtns, 1);
        header.Children.Add(headerBtns);
        Grid.SetRow(header, 0);
        root.Children.Add(header);

        var divider = new Border { Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("DividerBrush") };
        Grid.SetRow(divider, 1);
        root.Children.Add(divider);

        // Multi-tab strip
        _tabStrip = new StackPanel
        {
            Orientation = System.Windows.Controls.Orientation.Horizontal,
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            Margin = new Thickness(16, 12, 16, 4)
        };
        Grid.SetRow(_tabStrip, 2);
        root.Children.Add(_tabStrip);

        // Content area
        var bodyStack = new StackPanel
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            Margin = new Thickness(24, 12, 24, 20)
        };

        _imageCard = new Border
        {
            Background = System.Windows.Media.Brushes.White,
            BorderBrush = new SolidColorBrush(System.Windows.Media.Color.FromRgb(226, 232, 240)),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            Padding = new Thickness(12),
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            Margin = new Thickness(0, 0, 0, 14)
        };
        var imgContainer = new Grid { Width = 220, Height = 220 };
        _qrImage = new System.Windows.Controls.Image
        {
            Stretch = Stretch.Uniform,
            Visibility = Visibility.Collapsed
        };
        RenderOptions.SetBitmapScalingMode(_qrImage, BitmapScalingMode.HighQuality);
        _imagePlaceholder = new TextBlock
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            TextAlignment = TextAlignment.Center,
            TextWrapping = TextWrapping.Wrap,
            FontSize = 11.5,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        imgContainer.Children.Add(_qrImage);
        imgContainer.Children.Add(_imagePlaceholder);
        _imageCard.Child = imgContainer;
        bodyStack.Children.Add(_imageCard);

        _tabTitleText = new TextBlock
        {
            FontSize = 15,
            FontWeight = FontWeights.SemiBold,
            TextAlignment = TextAlignment.Center,
            TextWrapping = TextWrapping.Wrap,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary"),
            Margin = new Thickness(0, 0, 0, 6)
        };
        bodyStack.Children.Add(_tabTitleText);

        _tabDescText = new TextBlock
        {
            FontSize = 12.5,
            TextAlignment = TextAlignment.Center,
            TextWrapping = TextWrapping.Wrap,
            MaxWidth = 370,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary"),
            Margin = new Thickness(0, 0, 0, 12)
        };
        bodyStack.Children.Add(_tabDescText);

        _copyRow = new Border
        {
            Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(241, 245, 249)),
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(12, 7, 10, 7),
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            Margin = new Thickness(0, 0, 0, 12),
            Visibility = Visibility.Collapsed
        };
        var copyStack = new StackPanel
        {
            Orientation = System.Windows.Controls.Orientation.Horizontal,
            VerticalAlignment = VerticalAlignment.Center
        };
        _copyLabelText = new TextBlock
        {
            FontSize = 12,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 8, 0),
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        _copyValueText = new TextBlock
        {
            FontSize = 12.5,
            FontWeight = FontWeights.SemiBold,
            FontFamily = new System.Windows.Media.FontFamily("Consolas"),
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 10, 0),
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary")
        };
        _copyBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("btn.copy"),
            Padding = new Thickness(9, 3, 9, 3),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        _copyBtn.Click += async (_, _) =>
        {
            if (string.IsNullOrEmpty(_activeCopyValue)) return;
            try { System.Windows.Clipboard.SetText(_activeCopyValue); } catch { }
            _copyBtn.Content = L10n.T("community.copied");
            await Task.Delay(1600);
            _copyBtn.Content = L10n.T("btn.copy");
        };
        copyStack.Children.Add(_copyLabelText);
        copyStack.Children.Add(_copyValueText);
        copyStack.Children.Add(_copyBtn);
        _copyRow.Child = copyStack;
        bodyStack.Children.Add(_copyRow);

        _actionBtn = new System.Windows.Controls.Button
        {
            Padding = new Thickness(16, 7, 16, 7),
            FontSize = 12.5,
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            Visibility = Visibility.Collapsed,
            Style = (Style)System.Windows.Application.Current.FindResource("PrimaryButtonStyle")
        };
        _actionBtn.Click += (_, _) => CommunityImageHelper.OpenExternalUrl(_activeActionUrl);
        bodyStack.Children.Add(_actionBtn);

        _contentScroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Content = bodyStack
        };
        Grid.SetRow(_contentScroll, 3);
        root.Children.Add(_contentScroll);

        _emptyText = new TextBlock
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            TextAlignment = TextAlignment.Center,
            FontSize = 13,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary"),
            Visibility = Visibility.Collapsed
        };
        Grid.SetRow(_emptyText, 3);
        root.Children.Add(_emptyText);

        var outerBorder = new Border
        {
            BorderBrush = new SolidColorBrush(System.Windows.Media.Color.FromRgb(203, 213, 225)),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            Child = root
        };
        Content = outerBorder;

        _manager.FeedUpdated += OnFeedUpdated;
        Closed += (_, _) =>
        {
            _manager.FeedUpdated -= OnFeedUpdated;
            _imgCts?.Cancel();
            _imgCts?.Dispose();
        };

        RenderFromFeed();
        if (_manager.Feed == null)
            _ = _manager.RefreshAsync(force: false);
    }

    private void OnFeedUpdated()
    {
        Dispatcher.BeginInvoke(RenderFromFeed);
    }

    private void RenderFromFeed()
    {
        var cfg = _manager.Feed?.GroupChat;
        _titleText.Text = !string.IsNullOrWhiteSpace(cfg?.ModalTitle)
            ? cfg.ModalTitle
            : L10n.T("community.join_group_title");
        _subtitleText.Text = !string.IsNullOrWhiteSpace(cfg?.ModalSubtitle)
            ? cfg.ModalSubtitle
            : L10n.T("community.join_group_sub");

        var tabs = cfg?.Tabs ?? new List<GroupChatTab>();
        _tabStrip.Children.Clear();

        if (tabs.Count == 0)
        {
            _tabStrip.Visibility = Visibility.Collapsed;
            _contentScroll.Visibility = Visibility.Collapsed;
            _emptyText.Visibility = Visibility.Visible;
            _emptyText.Text = _manager.IsLoading ? L10n.T("community.loading") : L10n.T("community.group_empty");
            return;
        }

        _emptyText.Visibility = Visibility.Collapsed;
        _contentScroll.Visibility = Visibility.Visible;

        if (!tabs.Any(t => t.Id == _selectedTabId))
            _selectedTabId = tabs[0].Id;

        _tabStrip.Visibility = tabs.Count > 1 ? Visibility.Visible : Visibility.Collapsed;
        foreach (var tab in tabs)
        {
            bool selected = tab.Id == _selectedTabId;
            var btn = new System.Windows.Controls.Button
            {
                Content = tab.Label,
                Padding = new Thickness(14, 5, 14, 5),
                Margin = new Thickness(3, 0, 3, 0),
                FontSize = 12,
                FontWeight = selected ? FontWeights.SemiBold : FontWeights.Normal,
                Style = (Style)System.Windows.Application.Current.FindResource(
                    selected ? "PrimaryButtonStyle" : "SecondaryButtonStyle")
            };
            string tabId = tab.Id;
            btn.Click += (_, _) =>
            {
                _selectedTabId = tabId;
                RenderFromFeed();
            };
            _tabStrip.Children.Add(btn);
        }

        var active = tabs.First(t => t.Id == _selectedTabId);
        _tabTitleText.Text = active.Title;
        _tabDescText.Text = active.Description;

        _activeCopyValue = active.CopyValue;
        if (!string.IsNullOrWhiteSpace(active.CopyValue))
        {
            _copyLabelText.Text = active.CopyLabel ?? "";
            _copyLabelText.Visibility = string.IsNullOrWhiteSpace(active.CopyLabel) ? Visibility.Collapsed : Visibility.Visible;
            _copyValueText.Text = active.CopyValue;
            _copyRow.Visibility = Visibility.Visible;
        }
        else
        {
            _copyRow.Visibility = Visibility.Collapsed;
        }

        _activeActionUrl = active.ActionUrl;
        if (!string.IsNullOrWhiteSpace(active.ActionUrl))
        {
            _actionBtn.Content = !string.IsNullOrWhiteSpace(active.ActionLabel)
                ? active.ActionLabel
                : L10n.T("community.open_link");
            _actionBtn.Visibility = Visibility.Visible;
        }
        else
        {
            _actionBtn.Visibility = Visibility.Collapsed;
        }

        _imgCts?.Cancel();
        _imgCts?.Dispose();
        if (!string.IsNullOrWhiteSpace(active.ImageUrl))
        {
            _imageCard.Visibility = Visibility.Visible;
            _imgCts = new CancellationTokenSource();
            _ = CommunityImageHelper.LoadIntoImageAsync(_qrImage, _imagePlaceholder, active.ImageUrl, _imgCts.Token);
        }
        else
        {
            _imageCard.Visibility = Visibility.Collapsed;
        }
    }
}

public sealed class AnnouncementsDialog : Window
{
    private readonly CommunityFeedManager _manager;
    private readonly System.Windows.Controls.Button _markAllBtn;
    private readonly StackPanel _historyListPanel;
    private readonly TextBlock _historyCountText;
    private readonly Border _latestBadge;
    private readonly TextBlock _detailDateText;
    private readonly TextBlock _detailTitleText;
    private readonly TextBlock _detailSummaryText;
    private readonly Border _detailImageWrap;
    private readonly System.Windows.Controls.Image _detailImage;
    private readonly TextBlock _detailImagePlaceholder;
    private readonly System.Windows.Controls.RichTextBox _detailBodyViewer;
    private readonly System.Windows.Controls.Button _detailLinkBtn;
    private readonly Grid _splitGrid;
    private readonly TextBlock _emptyText;

    private string _selectedId = "";
    private string? _activeLinkUrl;
    private CancellationTokenSource? _imgCts;

    public AnnouncementsDialog(CommunityFeedManager manager)
    {
        _manager = manager;
        Title = L10n.T("community.announcements_title");
        Width = 700;
        Height = 490;
        MinWidth = 620;
        MinHeight = 430;
        WindowStartupLocation = WindowStartupLocation.CenterOwner;
        WindowStyle = WindowStyle.None;
        ResizeMode = ResizeMode.NoResize;
        ShowInTaskbar = false;
        UseLayoutRounding = true;
        SnapsToDevicePixels = true;
        Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("CardBg");

        WindowChrome.SetWindowChrome(this, new WindowChrome
        {
            CaptionHeight = 0,
            ResizeBorderThickness = new Thickness(0),
            GlassFrameThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            UseAeroCaptionButtons = false
        });

        SourceInitialized += (_, _) =>
        {
            IntPtr hwnd = new WindowInteropHelper(this).Handle;
            int roundPref = Win32Interop.DWMWCP_ROUND;
            Win32Interop.DwmSetWindowAttribute(hwnd, Win32Interop.DWMWA_WINDOW_CORNER_PREFERENCE, ref roundPref, sizeof(int));
        };

        var root = new Grid();
        root.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1) });
        root.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });

        // Header
        var header = new Grid
        {
            Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(248, 250, 252))
        };
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });
        header.ColumnDefinitions.Add(new ColumnDefinition { Width = GridLength.Auto });
        header.MouseLeftButtonDown += (_, e) =>
        {
            if (e.ButtonState == MouseButtonState.Pressed)
            {
                try { DragMove(); } catch { }
            }
        };

        var titleStack = new StackPanel { Margin = new Thickness(20, 14, 12, 12) };
        titleStack.Children.Add(new TextBlock
        {
            Text = L10n.T("community.announcements_title"),
            FontSize = 15.5,
            FontWeight = FontWeights.Bold,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary")
        });
        titleStack.Children.Add(new TextBlock
        {
            Text = L10n.T("community.announcements_sub"),
            FontSize = 11.5,
            Margin = new Thickness(0, 2, 0, 0),
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        });
        Grid.SetColumn(titleStack, 0);
        header.Children.Add(titleStack);

        var headerBtns = new StackPanel
        {
            Orientation = System.Windows.Controls.Orientation.Horizontal,
            VerticalAlignment = VerticalAlignment.Center,
            Margin = new Thickness(0, 0, 14, 0)
        };
        _markAllBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("community.mark_all_read"),
            Padding = new Thickness(10, 4, 10, 4),
            Margin = new Thickness(0, 0, 6, 0),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        _markAllBtn.Click += (_, _) => _manager.MarkAllAsRead();
        var refreshBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("community.refresh"),
            Padding = new Thickness(10, 4, 10, 4),
            Margin = new Thickness(0, 0, 6, 0),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        refreshBtn.Click += async (_, _) => await _manager.RefreshAsync(force: true);
        var closeBtn = new System.Windows.Controls.Button
        {
            Content = L10n.T("btn.close"),
            Padding = new Thickness(10, 4, 10, 4),
            FontSize = 11.5,
            Style = (Style)System.Windows.Application.Current.FindResource("SecondaryButtonStyle")
        };
        closeBtn.Click += (_, _) => Close();
        headerBtns.Children.Add(_markAllBtn);
        headerBtns.Children.Add(refreshBtn);
        headerBtns.Children.Add(closeBtn);
        Grid.SetColumn(headerBtns, 1);
        header.Children.Add(headerBtns);
        Grid.SetRow(header, 0);
        root.Children.Add(header);

        var divider = new Border { Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("DividerBrush") };
        Grid.SetRow(divider, 1);
        root.Children.Add(divider);

        // Split content: left history list, right detail
        _splitGrid = new Grid();
        _splitGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(225) });
        _splitGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1) });
        _splitGrid.ColumnDefinitions.Add(new ColumnDefinition { Width = new GridLength(1, GridUnitType.Star) });

        var leftPane = new Grid { Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(248, 250, 252)) };
        leftPane.RowDefinitions.Add(new RowDefinition { Height = GridLength.Auto });
        leftPane.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1) });
        leftPane.RowDefinitions.Add(new RowDefinition { Height = new GridLength(1, GridUnitType.Star) });

        var leftHeader = new Grid { Margin = new Thickness(12, 8, 12, 8) };
        leftHeader.Children.Add(new TextBlock
        {
            Text = L10n.T("community.history_list"),
            FontSize = 11,
            FontWeight = FontWeights.SemiBold,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        });
        _historyCountText = new TextBlock
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Right,
            FontSize = 10.5,
            FontFamily = new System.Windows.Media.FontFamily("Consolas"),
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        leftHeader.Children.Add(_historyCountText);
        Grid.SetRow(leftHeader, 0);
        leftPane.Children.Add(leftHeader);

        var leftDiv = new Border { Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("DividerBrush") };
        Grid.SetRow(leftDiv, 1);
        leftPane.Children.Add(leftDiv);

        _historyListPanel = new StackPanel { Margin = new Thickness(8) };
        var leftScroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Content = _historyListPanel
        };
        Grid.SetRow(leftScroll, 2);
        leftPane.Children.Add(leftScroll);
        Grid.SetColumn(leftPane, 0);
        _splitGrid.Children.Add(leftPane);

        var midDiv = new Border { Background = (SolidColorBrush)System.Windows.Application.Current.FindResource("DividerBrush") };
        Grid.SetColumn(midDiv, 1);
        _splitGrid.Children.Add(midDiv);

        // Right detail pane
        var detailStack = new StackPanel { Margin = new Thickness(20) };

        var metaRow = new StackPanel
        {
            Orientation = System.Windows.Controls.Orientation.Horizontal,
            Margin = new Thickness(0, 0, 0, 6)
        };
        _latestBadge = new Border
        {
            Background = new SolidColorBrush(System.Windows.Media.Color.FromArgb(40, 249, 115, 22)),
            CornerRadius = new CornerRadius(8),
            Padding = new Thickness(7, 2, 7, 2),
            Margin = new Thickness(0, 0, 8, 0),
            Child = new TextBlock
            {
                Text = L10n.T("community.latest_badge"),
                FontSize = 10,
                FontWeight = FontWeights.Bold,
                Foreground = new SolidColorBrush(System.Windows.Media.Color.FromRgb(234, 88, 12))
            }
        };
        _detailDateText = new TextBlock
        {
            FontSize = 11.5,
            FontFamily = new System.Windows.Media.FontFamily("Consolas"),
            VerticalAlignment = VerticalAlignment.Center,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        metaRow.Children.Add(_latestBadge);
        metaRow.Children.Add(_detailDateText);
        detailStack.Children.Add(metaRow);

        _detailTitleText = new TextBlock
        {
            FontSize = 17,
            FontWeight = FontWeights.Bold,
            TextWrapping = TextWrapping.Wrap,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary"),
            Margin = new Thickness(0, 0, 0, 6)
        };
        detailStack.Children.Add(_detailTitleText);

        _detailSummaryText = new TextBlock
        {
            FontSize = 12.5,
            TextWrapping = TextWrapping.Wrap,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary"),
            Margin = new Thickness(0, 0, 0, 12)
        };
        detailStack.Children.Add(_detailSummaryText);

        _detailImageWrap = new Border
        {
            CornerRadius = new CornerRadius(10),
            Background = new SolidColorBrush(System.Windows.Media.Color.FromRgb(241, 245, 249)),
            Padding = new Thickness(6),
            Margin = new Thickness(0, 0, 0, 14),
            Visibility = Visibility.Collapsed
        };
        var detailImgGrid = new Grid { MaxHeight = 210 };
        _detailImage = new System.Windows.Controls.Image
        {
            Stretch = Stretch.Uniform,
            MaxHeight = 200,
            Visibility = Visibility.Collapsed
        };
        RenderOptions.SetBitmapScalingMode(_detailImage, BitmapScalingMode.HighQuality);
        _detailImagePlaceholder = new TextBlock
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            Padding = new Thickness(16),
            FontSize = 11.5,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
        };
        detailImgGrid.Children.Add(_detailImage);
        detailImgGrid.Children.Add(_detailImagePlaceholder);
        _detailImageWrap.Child = detailImgGrid;
        detailStack.Children.Add(_detailImageWrap);

        _detailBodyViewer = new System.Windows.Controls.RichTextBox
        {
            IsReadOnly = true,
            IsDocumentEnabled = true,
            BorderThickness = new Thickness(0),
            Background = System.Windows.Media.Brushes.Transparent,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary"),
            VerticalScrollBarVisibility = ScrollBarVisibility.Disabled,
            HorizontalScrollBarVisibility = ScrollBarVisibility.Disabled,
            Padding = new Thickness(0),
            Margin = new Thickness(-4, 0, 0, 14)
        };
        detailStack.Children.Add(_detailBodyViewer);

        _detailLinkBtn = new System.Windows.Controls.Button
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Left,
            Padding = new Thickness(14, 6, 14, 6),
            FontSize = 12.5,
            Visibility = Visibility.Collapsed,
            Style = (Style)System.Windows.Application.Current.FindResource("PrimaryButtonStyle")
        };
        _detailLinkBtn.Click += (_, _) => CommunityImageHelper.OpenExternalUrl(_activeLinkUrl);
        detailStack.Children.Add(_detailLinkBtn);

        var rightScroll = new ScrollViewer
        {
            VerticalScrollBarVisibility = ScrollBarVisibility.Auto,
            Content = detailStack
        };
        Grid.SetColumn(rightScroll, 2);
        _splitGrid.Children.Add(rightScroll);

        Grid.SetRow(_splitGrid, 2);
        root.Children.Add(_splitGrid);

        _emptyText = new TextBlock
        {
            HorizontalAlignment = System.Windows.HorizontalAlignment.Center,
            VerticalAlignment = VerticalAlignment.Center,
            FontSize = 13,
            Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary"),
            Visibility = Visibility.Collapsed
        };
        Grid.SetRow(_emptyText, 2);
        root.Children.Add(_emptyText);

        var outerBorder = new Border
        {
            BorderBrush = new SolidColorBrush(System.Windows.Media.Color.FromRgb(203, 213, 225)),
            BorderThickness = new Thickness(1),
            CornerRadius = new CornerRadius(12),
            Child = root
        };
        Content = outerBorder;

        _manager.FeedUpdated += OnFeedUpdated;
        Closed += (_, _) =>
        {
            _manager.FeedUpdated -= OnFeedUpdated;
            _imgCts?.Cancel();
            _imgCts?.Dispose();
        };

        // Mark latest as read on open
        var latest = _manager.LatestAnnouncement;
        if (latest != null)
        {
            _selectedId = latest.Id;
            _manager.MarkAsRead(latest.Id);
        }

        RenderFromFeed();
        if (_manager.Feed == null)
            _ = _manager.RefreshAsync(force: false);
    }

    private void OnFeedUpdated()
    {
        Dispatcher.BeginInvoke(RenderFromFeed);
    }

    private void RenderFromFeed()
    {
        var items = _manager.Announcements;
        _markAllBtn.Visibility = _manager.HasUnreadAnnouncement ? Visibility.Visible : Visibility.Collapsed;

        if (items.Count == 0)
        {
            _splitGrid.Visibility = Visibility.Collapsed;
            _emptyText.Visibility = Visibility.Visible;
            _emptyText.Text = _manager.IsLoading ? L10n.T("community.loading") : L10n.T("community.announcements_empty");
            return;
        }

        _emptyText.Visibility = Visibility.Collapsed;
        _splitGrid.Visibility = Visibility.Visible;
        _historyCountText.Text = items.Count.ToString(CultureInfo.InvariantCulture);

        if (!items.Any(i => i.Id == _selectedId))
        {
            _selectedId = items[0].Id;
            _manager.MarkAsRead(_selectedId);
        }

        _historyListPanel.Children.Clear();
        for (int idx = 0; idx < items.Count; idx++)
        {
            var item = items[idx];
            bool selected = item.Id == _selectedId;
            bool unread = _manager.IsUnread(item);

            var card = new Border
            {
                CornerRadius = new CornerRadius(7),
                Padding = new Thickness(10, 8, 10, 8),
                Margin = new Thickness(0, 0, 0, 4),
                Cursor = System.Windows.Input.Cursors.Hand,
                Background = selected
                    ? new SolidColorBrush(System.Windows.Media.Color.FromArgb(30, 37, 99, 235))
                    : System.Windows.Media.Brushes.Transparent
            };

            var stack = new StackPanel();
            var topRow = new Grid { Margin = new Thickness(0, 0, 0, 3) };
            var leftMeta = new StackPanel { Orientation = System.Windows.Controls.Orientation.Horizontal };
            if (unread)
            {
                leftMeta.Children.Add(new Ellipse
                {
                    Width = 6,
                    Height = 6,
                    Fill = new SolidColorBrush(System.Windows.Media.Color.FromRgb(239, 68, 68)),
                    VerticalAlignment = VerticalAlignment.Center,
                    Margin = new Thickness(0, 0, 5, 0)
                });
            }
            if (idx == 0)
            {
                leftMeta.Children.Add(new Border
                {
                    Background = new SolidColorBrush(System.Windows.Media.Color.FromArgb(40, 249, 115, 22)),
                    CornerRadius = new CornerRadius(6),
                    Padding = new Thickness(5, 1, 5, 1),
                    Child = new TextBlock
                    {
                        Text = L10n.T("community.latest_badge"),
                        FontSize = 9,
                        FontWeight = FontWeights.Bold,
                        Foreground = new SolidColorBrush(System.Windows.Media.Color.FromRgb(234, 88, 12))
                    }
                });
            }
            topRow.Children.Add(leftMeta);
            topRow.Children.Add(new TextBlock
            {
                Text = CommunityImageHelper.FormatShortDate(item.PublishedAt),
                HorizontalAlignment = System.Windows.HorizontalAlignment.Right,
                FontSize = 10,
                FontFamily = new System.Windows.Media.FontFamily("Consolas"),
                Foreground = (SolidColorBrush)System.Windows.Application.Current.FindResource("TextSecondary")
            });
            stack.Children.Add(topRow);

            stack.Children.Add(new TextBlock
            {
                Text = item.Title,
                FontSize = 12,
                FontWeight = (selected || unread) ? FontWeights.SemiBold : FontWeights.Normal,
                TextWrapping = TextWrapping.Wrap,
                MaxHeight = 36,
                TextTrimming = TextTrimming.CharacterEllipsis,
                Foreground = selected
                    ? new SolidColorBrush(System.Windows.Media.Color.FromRgb(37, 99, 235))
                    : (SolidColorBrush)System.Windows.Application.Current.FindResource("TextPrimary")
            });

            card.Child = stack;
            string itemId = item.Id;
            card.MouseLeftButtonUp += (_, _) =>
            {
                _selectedId = itemId;
                _manager.MarkAsRead(itemId);
                RenderFromFeed();
            };
            _historyListPanel.Children.Add(card);
        }

        var active = items.First(i => i.Id == _selectedId);
        _latestBadge.Visibility = active.Id == items[0].Id ? Visibility.Visible : Visibility.Collapsed;
        _detailDateText.Text = CommunityImageHelper.FormatShortDate(active.PublishedAt);
        _detailTitleText.Text = active.Title;
        _detailSummaryText.Text = active.Summary;
        _detailSummaryText.Visibility = string.IsNullOrWhiteSpace(active.Summary) ? Visibility.Collapsed : Visibility.Visible;
        _detailBodyViewer.Document = SoftwareUpdateDialog.BuildMarkdownDocument(active.Body ?? "");
        _detailBodyViewer.Visibility = string.IsNullOrWhiteSpace(active.Body) ? Visibility.Collapsed : Visibility.Visible;

        _activeLinkUrl = active.LinkUrl;
        if (!string.IsNullOrWhiteSpace(active.LinkUrl))
        {
            _detailLinkBtn.Content = !string.IsNullOrWhiteSpace(active.LinkLabel)
                ? active.LinkLabel
                : L10n.T("community.open_link");
            _detailLinkBtn.Visibility = Visibility.Visible;
        }
        else
        {
            _detailLinkBtn.Visibility = Visibility.Collapsed;
        }

        _imgCts?.Cancel();
        _imgCts?.Dispose();
        if (!string.IsNullOrWhiteSpace(active.ImageUrl))
        {
            _detailImageWrap.Visibility = Visibility.Visible;
            _imgCts = new CancellationTokenSource();
            _ = CommunityImageHelper.LoadIntoImageAsync(_detailImage, _detailImagePlaceholder, active.ImageUrl, _imgCts.Token);
        }
        else
        {
            _detailImageWrap.Visibility = Visibility.Collapsed;
        }
    }
}
