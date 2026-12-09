import AppKit
import SwiftUI

// MARK: - Bottom-Left Sidebar Community & Announcements Strip

struct SidebarCommunityBar: View {
    @ObservedObject var manager: CommunityFeedManager

    private var groupTitle: String {
        let serverTitle = manager.feed?.groupChat.entryTitle.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return serverTitle.isEmpty ? L10n.t("community.join_group") : serverTitle
    }

    private var announcementTitle: String {
        let serverTitle = manager.feed?.announcements.entryTitle.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return serverTitle.isEmpty ? L10n.t("community.announcements") : serverTitle
    }

    private var showGroupChatButton: Bool {
        guard let feed = manager.feed else { return true }
        return feed.groupChat.enabled && !feed.groupChat.tabs.isEmpty
    }

    private var showAnnouncementsButton: Bool {
        guard let feed = manager.feed else { return true }
        return feed.announcements.enabled
    }

    var body: some View {
        if showGroupChatButton || showAnnouncementsButton {
            HStack(spacing: 6) {
                if showGroupChatButton {
                    // Join Group Chat button
                    Button {
                        manager.showingGroupChatSheet = true
                    } label: {
                        VStack(spacing: 4) {
                            SidebarEntryThumbnail(
                                imageURL: manager.feed?.groupChat.entryImageUrl,
                                fallbackSystemImage: "bubble.left.and.bubble.right.fill",
                                tint: .accentColor
                            )
                            Text(groupTitle)
                                .font(.system(size: 10.5, weight: .medium))
                                .lineLimit(1)
                                .truncationMode(.tail)
                        }
                        .frame(maxWidth: .infinity)
                        .padding(.vertical, 8)
                        .padding(.horizontal, 4)
                        .background(Color.primary.opacity(0.045))
                        .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .help(manager.feed?.groupChat.entrySubtitle.isEmpty == false ? (manager.feed?.groupChat.entrySubtitle ?? groupTitle) : groupTitle)
                }

                if showAnnouncementsButton {
                    // Announcements button with Red Dot badge
                    Button {
                        manager.showingAnnouncementsSheet = true
                    } label: {
                        ZStack(alignment: .topTrailing) {
                            VStack(spacing: 4) {
                                SidebarEntryThumbnail(
                                    imageURL: manager.feed?.announcements.entryImageUrl,
                                    fallbackSystemImage: "megaphone.fill",
                                    tint: .orange
                                )
                                Text(announcementTitle)
                                    .font(.system(size: 10.5, weight: .medium))
                                    .lineLimit(1)
                                    .truncationMode(.tail)
                            }
                            .frame(maxWidth: .infinity)
                            .padding(.vertical, 8)
                            .padding(.horizontal, 4)
                            .background(Color.primary.opacity(0.045))
                            .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))

                            if manager.hasUnreadAnnouncement {
                                Circle()
                                    .fill(Color.red)
                                    .frame(width: 8, height: 8)
                                    .overlay(
                                        Circle()
                                            .stroke(Color(nsColor: .controlBackgroundColor), lineWidth: 1.5)
                                    )
                                    .padding(5)
                            }
                        }
                        .contentShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                    }
                    .buttonStyle(.plain)
                    .help(manager.latestAnnouncement?.title ?? announcementTitle)
                }
            }
            .padding(.horizontal, 10)
            .padding(.bottom, 4)
        }
    }
}

private struct SidebarEntryThumbnail: View {
    let imageURL: String?
    let fallbackSystemImage: String
    let tint: Color
    @StateObject private var loader = RemoteImageLoader()

    var body: some View {
        Group {
            if let img = loader.image {
                Image(nsImage: img)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fill)
                    .frame(width: 22, height: 22)
                    .clipShape(RoundedRectangle(cornerRadius: 5, style: .continuous))
            } else {
                Image(systemName: fallbackSystemImage)
                    .font(.system(size: 14, weight: .semibold))
                    .foregroundStyle(tint)
                    .frame(width: 22, height: 22)
            }
        }
        .onAppear {
            loader.load(urlString: imageURL)
        }
        .onChange(of: imageURL) { _, newVal in
            loader.load(urlString: newVal)
        }
    }
}

// MARK: - Reusable R2 Image View

private struct R2RemoteImageView: View {
    let urlString: String?
    let maxWidth: CGFloat
    let maxHeight: CGFloat
    let cornerRadius: CGFloat
    let placeholderIcon: String
    @StateObject private var loader = RemoteImageLoader()

    var body: some View {
        ZStack {
            if let img = loader.image {
                Image(nsImage: img)
                    .resizable()
                    .interpolation(.high)
                    .aspectRatio(contentMode: .fit)
                    .frame(maxWidth: maxWidth, maxHeight: maxHeight)
                    .clipShape(RoundedRectangle(cornerRadius: cornerRadius, style: .continuous))
            } else if loader.isLoading {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(Color.primary.opacity(0.05))
                    .frame(width: min(maxWidth, 210), height: min(maxHeight, 210))
                    .overlay(ProgressView().controlSize(.small))
            } else {
                RoundedRectangle(cornerRadius: cornerRadius, style: .continuous)
                    .fill(Color.primary.opacity(0.05))
                    .frame(width: min(maxWidth, 210), height: min(maxHeight, 210))
                    .overlay(
                        VStack(spacing: 8) {
                            Image(systemName: placeholderIcon)
                                .font(.system(size: 32))
                                .foregroundStyle(.secondary.opacity(0.65))
                            Text(L10n.t("community.image_unavailable"))
                                .font(.system(size: 11))
                                .foregroundStyle(.secondary)
                        }
                        .padding(12)
                    )
            }
        }
        .onAppear {
            loader.load(urlString: urlString)
        }
        .onChange(of: urlString) { _, newVal in
            loader.load(urlString: newVal)
        }
    }
}

// MARK: - Join Group Chat Sheet (Multi-Tab + R2 Image)

struct GroupChatSheet: View {
    @ObservedObject var manager: CommunityFeedManager
    @Environment(\.dismiss) private var dismiss
    @State private var selectedTabID: String = ""
    @State private var copiedNotice: Bool = false

    private var tabs: [GroupChatTab] {
        manager.feed?.groupChat.tabs ?? []
    }

    private var activeTab: GroupChatTab? {
        tabs.first(where: { $0.id == selectedTabID }) ?? tabs.first
    }

    private var modalTitle: String {
        let s = manager.feed?.groupChat.modalTitle.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return s.isEmpty ? L10n.t("community.join_group_title") : s
    }

    private var modalSubtitle: String {
        let s = manager.feed?.groupChat.modalSubtitle.trimmingCharacters(in: .whitespacesAndNewlines) ?? ""
        return s.isEmpty ? L10n.t("community.join_group_sub") : s
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header
            HStack(alignment: .center, spacing: 10) {
                Image(systemName: "bubble.left.and.bubble.right.fill")
                    .font(.system(size: 18))
                    .foregroundStyle(Color.accentColor)
                VStack(alignment: .leading, spacing: 2) {
                    Text(modalTitle)
                        .font(.system(size: 15.5, weight: .bold))
                    Text(modalSubtitle)
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
                Spacer()
                Button {
                    Task { await manager.refresh(force: true) }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 12, weight: .medium))
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(manager.isLoading)
                .help(L10n.t("community.refresh"))

                Button(L10n.t("btn.close")) {
                    dismiss()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)

            Divider()

            if tabs.isEmpty {
                VStack(spacing: 12) {
                    if manager.isLoading {
                        ProgressView()
                        Text(L10n.t("community.loading"))
                            .font(.system(size: 12.5))
                            .foregroundStyle(.secondary)
                    } else {
                        Image(systemName: "person.2.slash")
                            .font(.system(size: 32))
                            .foregroundStyle(.secondary)
                        Text(L10n.t("community.group_empty"))
                            .font(.system(size: 13))
                            .foregroundStyle(.secondary)
                        Button(L10n.t("community.refresh")) {
                            Task { await manager.refresh(force: true) }
                        }
                        .buttonStyle(.borderedProminent)
                        .controlSize(.small)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
            } else {
                VStack(spacing: 14) {
                    // Multi-tab switcher
                    if tabs.count > 1 {
                        ScrollView(.horizontal, showsIndicators: false) {
                            HStack(spacing: 6) {
                                ForEach(tabs) { tab in
                                    let isSelected = (activeTab?.id == tab.id)
                                    Button {
                                        selectedTabID = tab.id
                                        copiedNotice = false
                                    } label: {
                                        Text(tab.label)
                                            .font(.system(size: 12.5, weight: isSelected ? .semibold : .regular))
                                            .padding(.horizontal, 14)
                                            .padding(.vertical, 6)
                                            .background(
                                                RoundedRectangle(cornerRadius: 7, style: .continuous)
                                                    .fill(isSelected ? Color.accentColor : Color.primary.opacity(0.06))
                                            )
                                            .foregroundStyle(isSelected ? Color.white : Color.primary)
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(.horizontal, 20)
                        }
                        .padding(.top, 14)
                    }

                    if let tab = activeTab {
                        ScrollView {
                            VStack(spacing: 14) {
                                // R2 Image Card (QR Code / Promo Image)
                                if let imgURL = tab.imageUrl, !imgURL.isEmpty {
                                    VStack {
                                        R2RemoteImageView(
                                            urlString: imgURL,
                                            maxWidth: 240,
                                            maxHeight: 240,
                                            cornerRadius: 10,
                                            placeholderIcon: "qrcode"
                                        )
                                    }
                                    .padding(12)
                                    .background(Color.white)
                                    .clipShape(RoundedRectangle(cornerRadius: 14, style: .continuous))
                                    .shadow(color: .black.opacity(0.08), radius: 8, y: 2)
                                }

                                VStack(spacing: 6) {
                                    if !tab.title.isEmpty {
                                        Text(tab.title)
                                            .font(.system(size: 15, weight: .semibold))
                                            .multilineTextAlignment(.center)
                                    }
                                    if !tab.description.isEmpty {
                                        Text(tab.description)
                                            .font(.system(size: 12.5))
                                            .foregroundStyle(.secondary)
                                            .multilineTextAlignment(.center)
                                            .fixedSize(horizontal: false, vertical: true)
                                    }
                                }
                                .padding(.horizontal, 12)

                                // Optional copyable ID / group number
                                if let copyValue = tab.copyValue, !copyValue.isEmpty {
                                    HStack(spacing: 8) {
                                        if let copyLabel = tab.copyLabel, !copyLabel.isEmpty {
                                            Text(copyLabel)
                                                .font(.system(size: 12))
                                                .foregroundStyle(.secondary)
                                        }
                                        Text(copyValue)
                                            .font(.system(size: 12.5, weight: .semibold, design: .monospaced))
                                            .textSelection(.enabled)
                                        Button {
                                            NSPasteboard.general.clearContents()
                                            NSPasteboard.general.setString(copyValue, forType: .string)
                                            copiedNotice = true
                                            Task {
                                                try? await Task.sleep(for: .seconds(1.8))
                                                copiedNotice = false
                                            }
                                        } label: {
                                            Label(
                                                copiedNotice ? L10n.t("community.copied") : L10n.t("btn.copy"),
                                                systemImage: copiedNotice ? "checkmark" : "doc.on.doc"
                                            )
                                            .font(.system(size: 11.5))
                                        }
                                        .buttonStyle(.bordered)
                                        .controlSize(.small)
                                    }
                                    .padding(.horizontal, 12)
                                    .padding(.vertical, 8)
                                    .background(Color.primary.opacity(0.045))
                                    .clipShape(RoundedRectangle(cornerRadius: 8, style: .continuous))
                                }

                                // Optional external link button
                                if let actionUrl = tab.actionUrl, !actionUrl.isEmpty, let url = URL(string: actionUrl) {
                                    Button {
                                        NSWorkspace.shared.open(url)
                                    } label: {
                                        Label(
                                            (tab.actionLabel?.isEmpty == false ? tab.actionLabel! : L10n.t("community.open_link")),
                                            systemImage: "arrow.up.right.square"
                                        )
                                        .font(.system(size: 12.5, weight: .semibold))
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 3)
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .controlSize(.regular)
                                }
                            }
                            .padding(.horizontal, 20)
                            .padding(.top, tabs.count > 1 ? 4 : 18)
                            .padding(.bottom, 18)
                            .frame(maxWidth: .infinity)
                        }
                    }
                }
            }
        }
        .frame(width: 440, height: 470)
        .onAppear {
            if selectedTabID.isEmpty, let first = tabs.first {
                selectedTabID = first.id
            }
            if manager.feed == nil {
                Task { await manager.refresh(force: false) }
            }
        }
        .onChange(of: tabs) { _, newTabs in
            if !newTabs.contains(where: { $0.id == selectedTabID }) {
                selectedTabID = newTabs.first?.id ?? ""
            }
        }
    }
}

// MARK: - Announcements Sheet (Latest + History List + R2 Image)

struct AnnouncementsSheet: View {
    @ObservedObject var manager: CommunityFeedManager
    @Environment(\.dismiss) private var dismiss
    @State private var selectedItemID: String = ""

    private var items: [AnnouncementItem] {
        manager.announcements
    }

    private var selectedItem: AnnouncementItem? {
        items.first(where: { $0.id == selectedItemID }) ?? items.first
    }

    var body: some View {
        VStack(spacing: 0) {
            // Header
            HStack(spacing: 10) {
                Image(systemName: "megaphone.fill")
                    .font(.system(size: 17))
                    .foregroundStyle(.orange)
                VStack(alignment: .leading, spacing: 2) {
                    Text(L10n.t("community.announcements_title"))
                        .font(.system(size: 15.5, weight: .bold))
                    Text(L10n.t("community.announcements_sub"))
                        .font(.system(size: 11.5))
                        .foregroundStyle(.secondary)
                }
                Spacer()
                if manager.hasUnreadAnnouncement {
                    Button(L10n.t("community.mark_all_read")) {
                        manager.markAllAsRead()
                    }
                    .buttonStyle(.bordered)
                    .controlSize(.small)
                }
                Button {
                    Task { await manager.refresh(force: true) }
                } label: {
                    Image(systemName: "arrow.clockwise")
                        .font(.system(size: 12, weight: .medium))
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
                .disabled(manager.isLoading)
                .help(L10n.t("community.refresh"))

                Button(L10n.t("btn.close")) {
                    dismiss()
                }
                .buttonStyle(.bordered)
                .controlSize(.small)
            }
            .padding(.horizontal, 20)
            .padding(.vertical, 14)

            Divider()

            if items.isEmpty {
                VStack(spacing: 12) {
                    if manager.isLoading {
                        ProgressView()
                        Text(L10n.t("community.loading"))
                            .font(.system(size: 12.5))
                            .foregroundStyle(.secondary)
                    } else {
                        Image(systemName: "tray")
                            .font(.system(size: 32))
                            .foregroundStyle(.secondary)
                        Text(L10n.t("community.announcements_empty"))
                            .font(.system(size: 13))
                            .foregroundStyle(.secondary)
                    }
                }
                .frame(maxWidth: .infinity, maxHeight: .infinity)
                .padding(24)
            } else {
                HStack(spacing: 0) {
                    // Left: History List
                    VStack(alignment: .leading, spacing: 0) {
                        HStack {
                            Text(L10n.t("community.history_list"))
                                .font(.system(size: 11, weight: .semibold))
                                .foregroundStyle(.secondary)
                            Spacer()
                            Text("\(items.count)")
                                .font(.system(size: 10.5, design: .monospaced))
                                .foregroundStyle(.secondary)
                        }
                        .padding(.horizontal, 12)
                        .padding(.vertical, 8)

                        Divider()

                        ScrollView {
                            LazyVStack(spacing: 4) {
                                ForEach(Array(items.enumerated()), id: \.element.id) { index, item in
                                    let isSelected = (selectedItem?.id == item.id)
                                    let isUnread = manager.isUnread(item)
                                    Button {
                                        selectedItemID = item.id
                                        manager.markAsRead(item.id)
                                    } label: {
                                        VStack(alignment: .leading, spacing: 4) {
                                            HStack(spacing: 5) {
                                                if isUnread {
                                                    Circle()
                                                        .fill(Color.red)
                                                        .frame(width: 6, height: 6)
                                                }
                                                if index == 0 {
                                                    Text(L10n.t("community.latest_badge"))
                                                        .font(.system(size: 9, weight: .bold))
                                                        .padding(.horizontal, 5)
                                                        .padding(.vertical, 1)
                                                        .background(Color.orange.opacity(0.18))
                                                        .foregroundStyle(.orange)
                                                        .clipShape(Capsule())
                                                } else if item.pinned {
                                                    Image(systemName: "pin.fill")
                                                        .font(.system(size: 9))
                                                        .foregroundStyle(.orange)
                                                }
                                                Spacer()
                                                Text(Self.formatDate(item.publishedAt))
                                                    .font(.system(size: 10, design: .monospaced))
                                                    .foregroundStyle(.secondary)
                                            }
                                            Text(item.title)
                                                .font(.system(size: 12.5, weight: isSelected || isUnread ? .semibold : .regular))
                                                .foregroundStyle(isSelected ? Color.accentColor : Color.primary)
                                                .lineLimit(2)
                                                .multilineTextAlignment(.leading)
                                        }
                                        .padding(.horizontal, 10)
                                        .padding(.vertical, 8)
                                        .frame(maxWidth: .infinity, alignment: .leading)
                                        .background(
                                            RoundedRectangle(cornerRadius: 7, style: .continuous)
                                                .fill(isSelected ? Color.accentColor.opacity(0.14) : Color.clear)
                                        )
                                        .contentShape(RoundedRectangle(cornerRadius: 7, style: .continuous))
                                    }
                                    .buttonStyle(.plain)
                                }
                            }
                            .padding(8)
                        }
                    }
                    .frame(width: 215)
                    .background(Color.primary.opacity(0.025))

                    Divider()

                    // Right: Selected Announcement Detail
                    if let item = selectedItem {
                        ScrollView {
                            VStack(alignment: .leading, spacing: 14) {
                                VStack(alignment: .leading, spacing: 6) {
                                    HStack(spacing: 6) {
                                        if items.first?.id == item.id {
                                            Text(L10n.t("community.latest_badge"))
                                                .font(.system(size: 10, weight: .bold))
                                                .padding(.horizontal, 7)
                                                .padding(.vertical, 2)
                                                .background(Color.orange.opacity(0.18))
                                                .foregroundStyle(.orange)
                                                .clipShape(Capsule())
                                        }
                                        if !item.publishedAt.isEmpty {
                                            Text(Self.formatDate(item.publishedAt))
                                                .font(.system(size: 11.5, design: .monospaced))
                                                .foregroundStyle(.secondary)
                                        }
                                    }
                                    Text(item.title)
                                        .font(.system(size: 17, weight: .bold))
                                        .textSelection(.enabled)
                                    if !item.summary.isEmpty {
                                        Text(item.summary)
                                            .font(.system(size: 12.5))
                                            .foregroundStyle(.secondary)
                                    }
                                }

                                if let imgURL = item.imageUrl, !imgURL.isEmpty {
                                    R2RemoteImageView(
                                        urlString: imgURL,
                                        maxWidth: 420,
                                        maxHeight: 220,
                                        cornerRadius: 10,
                                        placeholderIcon: "photo"
                                    )
                                    .frame(maxWidth: .infinity, alignment: .center)
                                }

                                if !item.body.isEmpty {
                                    MarkdownReleaseNotesView(markdown: item.body)
                                }

                                if let linkUrl = item.linkUrl, !linkUrl.isEmpty, let url = URL(string: linkUrl) {
                                    Button {
                                        NSWorkspace.shared.open(url)
                                    } label: {
                                        Label(
                                            (item.linkLabel?.isEmpty == false ? item.linkLabel! : L10n.t("community.open_link")),
                                            systemImage: "arrow.up.right.square"
                                        )
                                        .font(.system(size: 12.5, weight: .semibold))
                                    }
                                    .buttonStyle(.borderedProminent)
                                    .controlSize(.regular)
                                    .padding(.top, 4)
                                }
                            }
                            .padding(20)
                            .frame(maxWidth: .infinity, alignment: .leading)
                        }
                    }
                }
            }
        }
        .frame(width: 680, height: 470)
        .onAppear {
            if let latest = items.first {
                selectedItemID = latest.id
                manager.markAsRead(latest.id)
            }
            if manager.feed == nil {
                Task { await manager.refresh(force: false) }
            }
        }
        .onChange(of: items) { _, newItems in
            if !newItems.contains(where: { $0.id == selectedItemID }), let first = newItems.first {
                selectedItemID = first.id
                manager.markAsRead(first.id)
            }
        }
    }

    private static func formatDate(_ raw: String) -> String {
        let trimmed = raw.trimmingCharacters(in: .whitespacesAndNewlines)
        guard !trimmed.isEmpty else { return "" }
        let iso = ISO8601DateFormatter()
        iso.formatOptions = [.withInternetDateTime, .withFractionalSeconds]
        let date = iso.date(from: trimmed) ?? ISO8601DateFormatter().date(from: trimmed)
        if let date {
            let fmt = DateFormatter()
            fmt.dateFormat = "yyyy-MM-dd"
            return fmt.string(from: date)
        }
        return String(trimmed.prefix(10))
    }
}
