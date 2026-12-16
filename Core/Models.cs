namespace MegaSyncUnlocked.Core;

public enum SyncStatus { Idle, Syncing, Paused, Error }
public enum FileState { New, Pending, Syncing, Synced, DeletedLocal, Error, Ignored }
public enum JobState { Pending, Running, Done, Failed }
public enum JobType { SnapshotUpload, EnsureRemotePath, DownloadRestore, Prune }

public sealed class WatchedFolder
{
    public long Id { get; set; }
    public string LocalPath { get; set; } = "";
    public string RemoteRoot { get; set; } = "/Apps/MegaSyncUnlocked";
    public bool Enabled { get; set; } = true;
    public string Mode { get; set; } = "backup";
    public int FileCount { get; set; }
    public int VersionCount { get; set; }
    public long TotalSize { get; set; }
    public string? LastSnapshotUtc { get; set; }
}

public sealed class FileRecord
{
    public long Id { get; set; }
    public long FolderId { get; set; }
    public string RelPath { get; set; } = "";
    public FileState State { get; set; } = FileState.New;
    public long Size { get; set; }
    public long LastWriteUtcTicks { get; set; }
    public string? LastHash { get; set; }
    public string? LastSnapshotHash { get; set; }
    public DateTime? LastSnapshotUtc { get; set; }
    public DateTime? NextSnapshotAllowedUtc { get; set; }
    public bool PendingSnapshot { get; set; }
    public string? RemoteCurrentNodeId { get; set; }
    public DateTime? DeletedLocalUtc { get; set; }
    public DateTime? UpdatedUtc { get; set; }
}

public sealed class VersionRecord
{
    public long Id { get; set; }
    public long FileId { get; set; }
    public DateTime CreatedUtc { get; set; }
    public string Hash { get; set; } = "";
    public long Size { get; set; }
    public string RemoteNodeId { get; set; } = "";
    public string RemotePath { get; set; } = "";
    public string Reason { get; set; } = "change";
    public bool IsDailyCheckpoint { get; set; }
}

public sealed class SyncJob
{
    public long Id { get; set; }
    public JobType Type { get; set; }
    public string PayloadJson { get; set; } = "{}";
    public JobState State { get; set; } = JobState.Pending;
    public int Attempts { get; set; }
    public DateTime NextRunUtc { get; set; } = DateTime.UtcNow;
    public string? LastError { get; set; }
}

public sealed class AppSettings
{
    public bool StartWithWindows { get; set; } = false;
    public bool StartMinimized { get; set; } = true;
    public bool Paused { get; set; } = false;
    public int DebounceSeconds { get; set; } = 45;
    public int SnapshotCooldownMinutes { get; set; } = 5;
    public int RecentVersionsPerDay { get; set; } = 20;
    public int DailyRetentionDays { get; set; } = 30;
    public int MaxConcurrentUploads { get; set; } = 2;
    /// <summary>Also keep a plain, browsable copy of each file in MEGA. Turning it off halves uploads and storage.</summary>
    public bool KeepCurrentCopy { get; set; } = true;
    public string RemoteRoot { get; set; } = "/Apps/MegaSyncUnlocked";
    public string[] ExcludeFolders { get; set; } = DefaultExcludeFolders;
    public string[] ExcludePatterns { get; set; } = DefaultExcludePatterns;
    public int RecycleDays { get; set; } = 7;
    public DateTime? LastUpdateCheckUtc { get; set; }
    public string? UpdateVersion { get; set; }
    public string? UpdateReleaseUrl { get; set; }
    public string? UpdateInstallerUrl { get; set; }
    public string? UpdatePortableUrl { get; set; }
    public long StorageUsed => Quota.Used;
    public long StorageTotal => Quota.Total;
    public long Transferred => Quota.Sent;
    public bool BackupExeDll { get; set; } = true;

    public static readonly string[] DefaultExcludeFolders = new[]
    {
        ".git", ".svn", ".hg", "node_modules", "bin", "obj", "target", "build", "dist", "out",
        ".next", ".nuxt", ".cache", "__pycache__", ".venv", "venv", ".idea", ".vs"
    };
    public static readonly string[] DefaultExcludePatterns = new[]
    {
        "*.tmp", "*.temp", "*.partial", "*.crdownload", "~$*", "Thumbs.db", "desktop.ini", "*.d", "*.obj", "*.pdb"
    };
}

public sealed class StatusDto
{
    public SyncStatus Status { get; set; }
    public string StatusText { get; set; } = "Idle";
    public string? AccountEmail { get; set; }
    public string? SavedEmail { get; set; }
    public bool SignedIn { get; set; }
    public bool SessionExpired { get; set; }
    public int PendingCount { get; set; }
    public string? LastSyncUtc { get; set; }
    public string? LastError { get; set; }
    public WatchedFolder[] Folders { get; set; } = Array.Empty<WatchedFolder>();
    public AppSettings Settings { get; set; } = new();
    public ActivityItem[] Recent { get; set; } = Array.Empty<ActivityItem>();
    public TransferItem[] Transfers { get; set; } = Array.Empty<TransferItem>();
    public int ActiveTransfers { get; set; }
}

public sealed class ActivityItem
{
    public string TimeUtc { get; set; } = "";
    public string Level { get; set; } = "info";
    public string Message { get; set; } = "";
    public string? Path { get; set; }
}

public sealed class VersionDto
{
    public long Id { get; set; }
    public long FileId { get; set; }
    public string RelPath { get; set; } = "";
    public string CreatedUtc { get; set; } = "";
    public string Hash { get; set; } = "";
    public long Size { get; set; }
    public string Reason { get; set; } = "";
    public bool IsDailyCheckpoint { get; set; }
    public string RemotePath { get; set; } = "";
}

public sealed class FileDto
{
    public long Id { get; set; }
    public string RelPath { get; set; } = "";
    public string State { get; set; } = "";
    public long Size { get; set; }
    public string? LastSnapshotUtc { get; set; }
    public int VersionCount { get; set; }
    public bool DeletedLocal { get; set; }
}

public static class Quota { public static long Used, Total, Sent; public static volatile bool LoggingIn; }