using System;
using System.Collections.Generic;
using System.IO;
using System.Linq;
using CG.Web.MegaApiClient;
using Newtonsoft.Json;

namespace MegaSyncUnlocked.Core;

public sealed class MegaStore
{
    private readonly MegaApiClient _client = new MegaApiClient();
    private readonly object _lock = new();
    private INode? _root;

    public bool IsLoggedIn { get; private set; }
    public string? Email { get; private set; }

    public void LoginWithPassword(string email, string password)
    {
        lock (_lock)
        {
            Quota.LoggingIn = true; try { _client.Login(email, password); } finally { Quota.LoggingIn = false; }
            _quotaAt = default;
            Email = email;
            IsLoggedIn = true;
            _root = null;
        }
    }

    public string LoginAndGetSession(string email, string password)
    {
        lock (_lock)
        {
            MegaApiClient.LogonSessionToken token; Quota.LoggingIn = true; try { token = _client.Login(email, password); } finally { Quota.LoggingIn = false; }
            Email = email;
            IsLoggedIn = true;
            _root = null;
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
            _root = null;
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
            _root = null;
        }
    }

    private DateTime _quotaAt;
    public void RefreshQuota()
    {
        if (!IsLoggedIn || DateTime.UtcNow - _quotaAt < TimeSpan.FromMinutes(1)) return;
        _quotaAt = DateTime.UtcNow;
        lock (_lock) { var i = _client.GetAccountInformation(); Quota.Used = i.UsedQuota; Quota.Total = i.TotalQuota; }
    }

    private INode Root()
    {
        if (_root != null) return _root;
        var nodes = _client.GetNodes();
        _root = nodes.Single(n => n.Type == NodeType.Root);
        return _root;
    }

    public INode EnsureFolderPath(string remotePath)
    {
        lock (_lock)
        {
            var parts = remotePath.Replace('\\', '/').Split(new[] { '/' }, StringSplitOptions.RemoveEmptyEntries);
            INode current = Root();
            var all = _client.GetNodes().ToList();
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
            var parent = EnsureFolderPath(remoteFolderPath);
            var all = _client.GetNodes().ToList();
            var existing = all.FirstOrDefault(n => n.ParentId == parent.Id && n.Type == NodeType.File && string.Equals(n.Name, remoteName, StringComparison.Ordinal));
            if (existing != null)
            {
                try { _client.Delete(existing, true); } catch (Exception ex) { Logger.Warn("Failed to delete existing remote node before replace: " + ex.Message); }
            }
            using var fs = new FileStream(localPath, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete);
            var node = _client.Upload(fs, remoteName, parent);
            Quota.Sent += node.Size;
            return node;
        }
    }

    public void DownloadFile(string nodeId, string localPath)
    {
        lock (_lock)
        {
            var node = _client.GetNodes().Single(n => n.Id == nodeId);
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
            var node = _client.GetNodes().FirstOrDefault(n => n.Id == nodeId);
            if (node != null) _client.Delete(node, toTrash);
        }
    }

    private sealed class MegaSessionDto
    {
        public string? SessionId { get; set; }
        public string? MasterKey { get; set; }
    }
}
