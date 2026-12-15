using System;
using System.Collections.Generic;
using System.Linq;
using System.Threading;

namespace MegaSyncUnlocked.Core;

public sealed class TransferItem
{
    public long Id { get; set; }
    public string Name { get; set; } = "";
    public string Path { get; set; } = "";
    public long Size { get; set; }
    public long Done { get; set; }
    /// <summary>active | done | failed</summary>
    public string State { get; set; } = "active";
    public string? Error { get; set; }
    public string StartedUtc { get; set; } = "";
    public string? FinishedUtc { get; set; }
}

/// <summary>
/// Thread-safe list of in-flight and recently finished uploads. It feeds the Transfers page,
/// the tray popup and the real "Syncing" state (syncing == something is actually in flight).
/// </summary>
public sealed class TransferTracker
{
    private const int MaxFinished = 120;
    private readonly object _l = new();
    private readonly List<TransferItem> _items = new();
    private long _next;
    private long _lastProgressRaise;

    public event Action? Changed;

    public int ActiveCount { get { lock (_l) return _items.Count(i => i.State == "active"); } }

    public long Begin(string relPath, long size)
    {
        long id;
        lock (_l)
        {
            id = ++_next;
            _items.Add(new TransferItem
            {
                Id = id,
                Name = System.IO.Path.GetFileName(relPath),
                Path = relPath,
                Size = size,
                State = "active",
                StartedUtc = DateTime.UtcNow.ToString("o")
            });
        }
        Raise();
        return id;
    }

    /// <summary>Each snapshot uploads the file twice (History + Current), so Done can reach 2x Size.</summary>
    public void AddBytes(long id, long bytes)
    {
        lock (_l)
        {
            var it = _items.FirstOrDefault(i => i.Id == id);
            if (it == null) return;
            it.Done += bytes;
        }
        var now = Environment.TickCount64;
        if (now - Interlocked.Read(ref _lastProgressRaise) < 700) return;
        Interlocked.Exchange(ref _lastProgressRaise, now);
        Raise();
    }

    public void Complete(long id) => Finish(id, "done", null);
    public void Fail(long id, string error) => Finish(id, "failed", error);

    private void Finish(long id, string state, string? error)
    {
        lock (_l)
        {
            var it = _items.FirstOrDefault(i => i.Id == id);
            if (it == null) return;
            it.State = state;
            it.Error = error;
            it.FinishedUtc = DateTime.UtcNow.ToString("o");
            if (state == "done") it.Done = it.Size * 2;
            var finished = _items.Where(i => i.State != "active").OrderBy(i => i.FinishedUtc).ToList();
            for (int i = 0; i < finished.Count - MaxFinished; i++) _items.Remove(finished[i]);
        }
        Raise();
    }

    public TransferItem[] Snapshot()
    {
        lock (_l)
        {
            return _items
                .OrderBy(i => i.State == "active" ? 0 : 1)
                .ThenByDescending(i => i.FinishedUtc ?? i.StartedUtc)
                .Take(100)
                .Select(i => new TransferItem
                {
                    Id = i.Id, Name = i.Name, Path = i.Path, Size = i.Size, Done = i.Done,
                    State = i.State, Error = i.Error, StartedUtc = i.StartedUtc, FinishedUtc = i.FinishedUtc
                })
                .ToArray();
        }
    }

    private void Raise() { try { Changed?.Invoke(); } catch { } }
}
