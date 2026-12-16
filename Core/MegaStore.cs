using System.IO;
using CG.Web.MegaApiClient;
using Newtonsoft.Json;

namespace MegaSyncUnlocked.Core;

public sealed class MegaStore
{
    private MegaApiClient _client = NewClient();

    private static MegaApiClient NewClient()
    {
        try
        {
            var ver = typeof(MegaStore).Assembly.GetName().Version?.ToString(3) ?? "1.0.0";
            var ua = new System.Net.Http.Headers.ProductInfoHeaderValue("MegaSyncUnlocked", ver);
            return new MegaApiClient(new Options(computeApiRequestRetryWaitDelay: ApiRetryDelay), new CG.Web.MegaApiClient.WebClient(180_000, ua));
        }
        catch { return new MegaApiClient(new Options(computeApiRequestRetryWaitDelay: ApiRetryDelay)); }
    }

    /// <summary>
    /// The library default retries MEGA's "try again" answer up to 17 times with delays growing to about a
    /// minute, while holding the lock every API call shares, so all uploads freeze. Give up after about
    /// four seconds instead; WithRetry and the adaptive gate take over from there.
    /// </summary>
    private static bool ApiRetryDelay(int attempt, out TimeSpan delay)
    {
        if (attempt > 4) { delay = default; return false; }
        delay = TimeSpan.FromMilliseconds(250 * Math.Pow(2, attempt - 1));
        return true;
    }

    private readonly AdaptiveGate _gate = new();

    /// <summary>Upper bound for simultaneous MEGA transfers; the gate lowers it automatically while MEGA pushes back.</summary>
    public void SetMaxParallel(int n) => _gate.SetMax(n);

    private readonly object _lock = new();
    private INode? _root;
    private List<INode>? _nodes;
    private DateTime _nodesAt;

    [ThreadStatic] public static Action<long>? ProgressSink;

    // Lookup caches, valid only for the node list instance they were built from. Every place that sets
    // _nodes = null makes the next Nodes() return a new list, which invalidates them automatically.
    private readonly Dictionary<string, INode> _folderCache = new(StringComparer.Ordinal);
    private Dictionary<string, Dictionary<string, INode>>? _fileIdx;
    private List<INode>? _cacheFor;

    private void SyncCaches(List<INode> all)
    {
        if (ReferenceEquals(_cacheFor, all)) return;
        _folderCache.Clear();
        _fileIdx = null;
        _cacheFor = all;
    }

    private Dictionary<string, Dictionary<string, INode>> FileIndex()
    {
        var all = Nodes();
        SyncCaches(all);
        if (_fileIdx != null) return _fileIdx;
        var idx = new Dictionary<string, Dictionary<string, INode>>(StringComparer.Ordinal);
        foreach (var n in all)
        {
            if (n.Type != NodeType.File || n.ParentId == null || n.Name == null) continue;
            if (!idx.TryGetValue(n.ParentId, out var kids)) idx[n.ParentId] = kids = new Dictionary<string, INode>(StringComparer.Ordinal);
            kids[n.Name] = n;
        }
        return _fileIdx = idx;
    }

    private static bool IsRetryable(Exception? ex)
    {
        for (var e = ex; e != null; e = e.InnerException)
        {
            if (e is ApiException api && api.ApiResultCode == ApiResultCode.RequestFailedRetry) return true;
            if (e is System.Net.Http.HttpRequestException || e is TimeoutException) return true;
            if (e is AggregateException agg && agg.InnerExceptions.Any(IsRetryable)) return true;
        }
        return false;
    }

    /// <summary>
    /// Runs one MEGA operation through the shared gate. When MEGA answers "try again" (rate limit / congestion)
    /// the gate pauses every transfer together and halves the allowed parallelism, instead of each thread
    /// hammering the API on its own; it recovers gradually after successes.
    /// </summary>
    private T WithRetry<T>(Func<T> action)
    {
        for (var attempt = 0; ; attempt++)
        {
            try
            {
                using (_gate.Enter())
                {
                    var result = action();
                    _gate.Succeeded();
                    return result;
                }
            }
            catch (Exception ex) when (attempt < 4 && IsRetryable(ex) && !IsSessionError(ex))
            {
                Logger.Warn($"MEGA asked to retry ({ex.Message}); backing off (attempt {attempt + 1})");
                _gate.Throttled();
            }
        }
    }

    public bool IsLoggedIn { get; private set; }
    public string? Email { get; private set; }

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
        _nodes = null;
        return Nodes().FirstOrDefault(n => n.Id == nodeId);
    }

    public INode EnsureFolderPath(string remotePath)
    {
        lock (_lock)
        {
            var parts = remotePath.Replace('\\', '/').Split(new[] { '/' }, StringSplitOptions.RemoveEmptyEntries);
            var all = Nodes();
            SyncCaches(all);
            INode current = Root();
            var key = "";
            foreach (var part in parts)
            {
                key += "/" + part;
                if (_folderCache.TryGetValue(key, out var cached)) { current = cached; continue; }
                var parentId = current.Id;
                var next = all.FirstOrDefault(n => n.Type == NodeType.Directory && n.ParentId == parentId && string.Equals(n.Name, part, StringComparison.Ordinal));
                if (next == null)
                {
                    var client = _client; var parent = current;
                    next = WithRetry(() => client.CreateFolder(part, parent));
                    all.Add(next);
                }
                _folderCache[key] = next;
                current = next;
            }
            return current;
        }
    }

    /// <summary>
    /// Uploads a file. The global lock is held only to look up / create the remote folder and to update the
    /// node cache; the transfer itself runs unlocked so several uploads can be in flight at once.
    /// </summary>
    public INode UploadFile(string localPath, string remoteFolderPath, string remoteName, bool replaceExisting = true)
    {
        MegaApiClient client;
        INode parent;
        INode? existing = null;
        lock (_lock)
        {
            client = _client;
            parent = EnsureFolderPath(remoteFolderPath);
            if (replaceExisting && FileIndex().TryGetValue(parent.Id, out var kids) && kids.TryGetValue(remoteName, out var hit))
                existing = hit;
        }

        INode node;
        try
        {
            var sink = ProgressSink;
            node = WithRetry(() =>
            {
                using var fs = new FileStream(localPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
                using var counted = new ProgressStream(fs, n =>
                {
                    Interlocked.Add(ref Quota.Sent, n);
                    sink?.Invoke(n);
                });
                return client.Upload(counted, remoteName, parent);
            });
        }
        catch (Exception ex)
        {
            // Throw the node cache away only for genuine remote-state errors (e.g. a parent that no longer exists).
            // Local read problems and "try again" answers say nothing about the cache, and a refetch is slow.
            if (ex is ApiException api && !IsRetryable(api) && api.ApiResultCode != ApiResultCode.TooManyRequests) lock (_lock) { _nodes = null; }
            throw;
        }

        lock (_lock)
        {
            // Only touch the cache if it is still the one we looked things up in; otherwise the next
            // refresh already contains the new node.
            if (_nodes != null && ReferenceEquals(_cacheFor, _nodes))
            {
                _nodes.Add(node);
                if (_fileIdx != null && node.ParentId != null && node.Name != null)
                {
                    if (!_fileIdx.TryGetValue(node.ParentId, out var kids)) _fileIdx[node.ParentId] = kids = new Dictionary<string, INode>(StringComparer.Ordinal);
                    kids[node.Name] = node;
                }
            }
        }

        if (existing != null)
        {
            // Replace only after the new copy is safely in MEGA (the old one goes to the MEGA bin).
            try
            {
                WithRetry(() => { client.Delete(existing, true); return 0; });
                lock (_lock)
                {
                    _nodes?.RemoveAll(n => n.Id == existing.Id);
                    if (_fileIdx != null && existing.ParentId != null && _fileIdx.TryGetValue(existing.ParentId, out var kids)
                        && kids.TryGetValue(existing.Name ?? "", out var cur) && cur.Id == existing.Id)
                        kids.Remove(existing.Name ?? "");
                }
            }
            catch (Exception ex) { Logger.Warn("Failed to remove previous remote copy after upload: " + ex.Message); }
        }
        return node;
    }

    public void DownloadFile(string nodeId, string localPath)
    {
        INode node;
        MegaApiClient client;
        lock (_lock)
        {
            node = FindNode(nodeId) ?? throw new InvalidOperationException("The remote file no longer exists in MEGA.");
            client = _client;
        }
        var dir = Path.GetDirectoryName(localPath);
        if (!string.IsNullOrEmpty(dir)) Directory.CreateDirectory(dir);
        var tmp = localPath + ".tmp";
        try { File.Delete(tmp); } catch { }
        WithRetry(() => { client.DownloadFile(node, tmp); return 0; });
        if (File.Exists(localPath)) File.Replace(tmp, localPath, null);
        else File.Move(tmp, localPath);
    }

    public void DeleteNode(string nodeId, bool toTrash = true)
    {
        lock (_lock)
        {
            var node = FindNode(nodeId);
            if (node != null) { var c = _client; WithRetry(() => { c.Delete(node, toTrash); return 0; }); Nodes().RemoveAll(n => n.Id == nodeId); _fileIdx = null; }
        }
    }

    private sealed class MegaSessionDto
    {
        public string? SessionId { get; set; }
        public string? MasterKey { get; set; }
    }
}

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


/// <summary>
/// Shared throttle for MEGA transfers: limits parallelism, pauses everyone together when MEGA asks us to
/// slow down, and ramps back up after consecutive successes (additive increase, multiplicative decrease).
/// </summary>
internal sealed class AdaptiveGate
{
    private readonly object _l = new();
    private int _max = 4, _allowed = 4, _running, _goodStreak, _penaltySeconds;
    private DateTime _pauseUntil = DateTime.MinValue;

    public void SetMax(int max)
    {
        lock (_l)
        {
            _max = Math.Clamp(max, 1, 16);
            _allowed = Math.Min(Math.Max(_allowed, 1), _max);
            if (_penaltySeconds == 0) _allowed = _max;
            Monitor.PulseAll(_l);
        }
    }

    public IDisposable Enter()
    {
        lock (_l)
        {
            while (true)
            {
                var wait = _pauseUntil - DateTime.UtcNow;
                if (wait > TimeSpan.Zero) { Monitor.Wait(_l, wait); continue; }
                if (_running < _allowed) { _running++; return new Slot(this); }
                Monitor.Wait(_l, 500);
            }
        }
    }

    private void Exit() { lock (_l) { _running--; Monitor.PulseAll(_l); } }

    public void Throttled()
    {
        lock (_l)
        {
            _goodStreak = 0;
            _penaltySeconds = _penaltySeconds == 0 ? 2 : Math.Min(_penaltySeconds * 2, 60);
            var until = DateTime.UtcNow.AddSeconds(_penaltySeconds);
            if (until > _pauseUntil) _pauseUntil = until;
            _allowed = Math.Max(1, _allowed / 2);
            Logger.Warn($"MEGA is throttling us: pausing transfers {_penaltySeconds}s, parallelism now {_allowed}");
        }
    }

    public void Succeeded()
    {
        lock (_l)
        {
            if (++_goodStreak < 5) return;
            _goodStreak = 0;
            if (_penaltySeconds > 0) _penaltySeconds /= 2;
            if (_allowed < _max) { _allowed++; Monitor.PulseAll(_l); }
        }
    }

    private sealed class Slot : IDisposable
    {
        private AdaptiveGate? _g;
        public Slot(AdaptiveGate g) { _g = g; }
        public void Dispose() { Interlocked.Exchange(ref _g, null)?.Exit(); }
    }
}