using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using System.Threading;
using System.Threading.Tasks;
using CG.Web.MegaApiClient;
using Newtonsoft.Json;

namespace MegaSyncUnlocked.Core;

public sealed class MegaStore
{
    private MegaApiClient _client = NewClient();

    /// <summary>
    /// The user agent is what MEGA shows under "Account > Session history", so identify as this app
    /// instead of the library's default "MegaApiClient/x.y".
    /// </summary>
    private static MegaApiClient NewClient()
    {
        try
        {
            var ver = typeof(MegaStore).Assembly.GetName().Version?.ToString(3) ?? "1.0.0";
            var ua = new System.Net.Http.Headers.ProductInfoHeaderValue("MegaSyncUnlocked", ver);
            return new MegaApiClient(new Options(), new CG.Web.MegaApiClient.WebClient(Timeout.Infinite, ua));
        }
        catch { return new MegaApiClient(); }
    }

    private readonly object _lock = new();
    private INode? _root;
    private List<INode>? _nodes;
    private DateTime _nodesAt;

    /// <summary>
    /// Receives the number of bytes read from the local file while an upload runs. Set by the sync
    /// engine on the worker thread right before it creates a snapshot.
    /// </summary>
    [ThreadStatic] public static Action<long>? ProgressSink;

    public bool IsLoggedIn { get; private set; }
    public string? Email { get; private set; }

    /// <summary>True when MEGA rejected our session (e.g. the user signed out on mega.io): API error -15 "bad session id".</summary>
    public static bool IsSessionError(Exception? ex)
    {
        for (var e = ex; e != null; e = e.InnerException)
        {
            if (e is ApiException api && (int)api.ApiResultCode == -15) return true;
            if (e is AggregateException agg && agg.InnerExceptions.Any(IsSessionError)) return true;
            if (e is NotSupportedException && e.Message.IndexOf("not logged", StringComparison.OrdinalIgnoreCase) >= 0) return true;
        }
        return false;
    }

    /// <summary>
    /// Throws away the dead session. A fresh client is needed because MegaApiClient refuses a new
    /// login while it still believes it is logged in, and Logout() itself fails on a dead session.
    /// </summary>
    public void ResetClient()
    {
        lock (_lock)
        {
            _client = NewClient();
            IsLoggedIn = false;
            _root = null; _nodes = null;
            _quotaAt = default;
            Quota.Used = Quota.Total = 0;
        }
    }

    public void LoginWithPassword(string email, string password)
    {
        lock (_lock)
        {
            Quota.LoggingIn = true; try { _client.Login(email, password); } finally { Quota.LoggingIn = false; }
            _quotaAt = default;
            Email = email;
            IsLoggedIn = true;
            _root = null; _nodes = null;
        }
    }

    public string LoginAndGetSession(string email, string password)
    {
        lock (_lock)
        {
            MegaApiClient.LogonSessionToken token; Quota.LoggingIn = true; try { token = _client.Login(email, password); } finally { Quota.LoggingIn = false; }
            Email = email;
            IsLoggedIn = true;
            _root = null; _nodes = null;
            return JsonConvert.SerializeObject(new MegaSessionDto
            {
                SessionId = token.SessionId,
                MasterKey = Convert.ToBase64String(token.MasterKey ?? Array.Empty<byte>())
            });
        }
    }

    public void LoginWithSession(string sessionJson, string? email = null)
    {
        lock (_lock)
        {
            var dto = JsonConvert.DeserializeObject<MegaSessionDto>(sessionJson);
            if (dto == null || string.IsNullOrWhiteSpace(dto.SessionId) || string.IsNullOrWhiteSpace(dto.MasterKey))
                throw new InvalidOperationException("Invalid MEGA session token.");
            var token = new MegaApiClient.LogonSessionToken(dto.SessionId, Convert.FromBase64String(dto.MasterKey));
            Quota.LoggingIn = true; try { _client.Login(token); } finally { Quota.LoggingIn = false; }
            Email = email;
            IsLoggedIn = true;
            _root = null; _nodes = null;
        }
    }

    public void Logout()
    {
        lock (_lock)
        {
            try { if (IsLoggedIn) _client.Logout(); } catch { }
            IsLoggedIn = false;
            Email = null;
            Quota.Used = Quota.Total = Quota.Sent = 0; _quotaAt = default;
            _root = null; _nodes = null;
        }
    }

    public enum RootRename { NoSource, Renamed, TargetExists, Unsupported }

    /// <summary>Renames a MEGA folder in place (same parent), keeping every node id and all history inside it.</summary>
    public RootRename RenameRemoteFolder(string oldPath, string newPath)
    {
        lock (_lock)
        {
            var o = oldPath.Split('/', StringSplitOptions.RemoveEmptyEntries);
            var n = newPath.Split('/', StringSplitOptions.RemoveEmptyEntries);
            if (o.Length == 0 || o.Length != n.Length) return RootRename.Unsupported;
            for (int i = 0; i < o.Length - 1; i++)
                if (!string.Equals(o[i], n[i], StringComparison.OrdinalIgnoreCase)) return RootRename.Unsupported;

            var all = Nodes();
            INode? Find(string[] parts)
            {
                INode? cur = Root();
                foreach (var part in parts)
                {
                    var parent = cur;
                    cur = all.FirstOrDefault(x => x.Type == NodeType.Directory && x.ParentId == parent!.Id && string.Equals(x.Name, part, StringComparison.OrdinalIgnoreCase));
                    if (cur == null) return null;
                }
                return cur;
            }

            var src = Find(o);
            if (src == null) return RootRename.NoSource;
            if (Find(n) != null) return RootRename.TargetExists;
            _client.Rename(src, n[^1]);
            _nodes = null;
            return RootRename.Renamed;
        }
    }

    private DateTime _quotaAt;
    public void RefreshQuota()
    {
        if (!IsLoggedIn || DateTime.UtcNow - _quotaAt < TimeSpan.FromMinutes(1)) return;
        _quotaAt = DateTime.UtcNow;
        lock (_lock) { var i = _client.GetAccountInformation(); Quota.Used = i.UsedQuota; Quota.Total = i.TotalQuota; }
    }

    /// <summary>
    /// GetNodes() downloads the whole MEGA tree. Calling it for every upload made large backups
    /// crawl (and look like they were syncing forever), so the tree is cached and kept up to date
    /// locally as nodes are created or deleted. Callers must hold _lock.
    /// </summary>
    private List<INode> Nodes()
    {
        if (_nodes == null || DateTime.UtcNow - _nodesAt > TimeSpan.FromMinutes(15))
        {
            _nodes = _client.GetNodes().ToList();
            _nodesAt = DateTime.UtcNow;
            _root = null;
        }
        return _nodes;
    }

    private INode Root()
    {
        var nodes = Nodes();
        if (_root != null) return _root;
        _root = nodes.Single(n => n.Type == NodeType.Root);
        return _root;
    }

    private INode? FindNode(string nodeId)
    {
        var hit = Nodes().FirstOrDefault(n => n.Id == nodeId);
        if (hit != null) return hit;
        _nodes = null; // stale cache: refresh once
        return Nodes().FirstOrDefault(n => n.Id == nodeId);
    }

    public INode EnsureFolderPath(string remotePath)
    {
        lock (_lock)
        {
            var parts = remotePath.Replace('\\', '/').Split(new[] { '/' }, StringSplitOptions.RemoveEmptyEntries);
            INode current = Root();
            var all = Nodes();
            foreach (var part in parts)
            {
                var next = all.FirstOrDefault(n => n.Type == NodeType.Directory && n.ParentId == current.Id && string.Equals(n.Name, part, StringComparison.Ordinal));
                if (next == null)
                {
                    next = _client.CreateFolder(part, current);
                    all.Add(next);
                }
                current = next;
            }
            return current;
        }
    }

    public INode UploadFile(string localPath, string remoteFolderPath, string remoteName)
    {
        lock (_lock)
        {
            try
            {
                var parent = EnsureFolderPath(remoteFolderPath);
                var all = Nodes();
                var existing = all.FirstOrDefault(n => n.ParentId == parent.Id && n.Type == NodeType.File && string.Equals(n.Name, remoteName, StringComparison.Ordinal));
                if (existing != null)
                {
                    try { _client.Delete(existing, true); all.RemoveAll(n => n.Id == existing.Id); }
                    catch (Exception ex) { Logger.Warn("Failed to delete existing remote node before replace: " + ex.Message); }
                }
                var sink = ProgressSink;
                using var fs = new FileStream(localPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
                using var counted = new ProgressStream(fs, n =>
                {
                    Interlocked.Add(ref Quota.Sent, n);
                    sink?.Invoke(n);
                });
                var node = _client.Upload(counted, remoteName, parent);
                all.Add(node);
                return node;
            }
            catch
            {
                _nodes = null; // the cached tree may be stale (e.g. folders removed in MEGA); reload next time
                throw;
            }
        }
    }

    public void DownloadFile(string nodeId, string localPath)
    {
        lock (_lock)
        {
            var node = FindNode(nodeId) ?? throw new InvalidOperationException("The remote file no longer exists in MEGA.");
            var dir = Path.GetDirectoryName(localPath);
            if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
            var tmp = localPath + ".tmp";
            _client.DownloadFile(node, tmp);
            if (File.Exists(localPath)) File.Replace(tmp, localPath, null);
            else File.Move(tmp, localPath);
        }
    }

    public void DeleteNode(string nodeId, bool toTrash = true)
    {
        lock (_lock)
        {
            var node = FindNode(nodeId);
            if (node != null) { _client.Delete(node, toTrash); Nodes().RemoveAll(n => n.Id == nodeId); }
        }
    }

    private sealed class MegaSessionDto
    {
        public string? SessionId { get; set; }
        public string? MasterKey { get; set; }
    }
}

/// <summary>Read-only wrapper that reports how many bytes have been read from the inner stream.</summary>
internal sealed class ProgressStream : Stream
{
    private readonly Stream _inner;
    private readonly Action<long> _onRead;

    public ProgressStream(Stream inner, Action<long> onRead) { _inner = inner; _onRead = onRead; }

    public override bool CanRead => _inner.CanRead;
    public override bool CanSeek => _inner.CanSeek;
    public override bool CanWrite => false;
    public override long Length => _inner.Length;
    public override long Position { get => _inner.Position; set => _inner.Position = value; }
    public override void Flush() { }
    public override long Seek(long offset, SeekOrigin origin) => _inner.Seek(offset, origin);
    public override void SetLength(long value) => throw new NotSupportedException();
    public override void Write(byte[] buffer, int offset, int count) => throw new NotSupportedException();

    public override int Read(byte[] buffer, int offset, int count)
    {
        var n = _inner.Read(buffer, offset, count);
        if (n > 0) _onRead(n);
        return n;
    }

    public override async Task<int> ReadAsync(byte[] buffer, int offset, int count, CancellationToken cancellationToken)
    {
        var n = await _inner.ReadAsync(buffer, offset, count, cancellationToken).ConfigureAwait(false);
        if (n > 0) _onRead(n);
        return n;
    }

    public override async ValueTask<int> ReadAsync(Memory<byte> buffer, CancellationToken cancellationToken = default)
    {
        var n = await _inner.ReadAsync(buffer, cancellationToken).ConfigureAwait(false);
        if (n > 0) _onRead(n);
        return n;
    }
}
