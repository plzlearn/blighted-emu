// SPDX-License-Identifier: GPL-3.0-or-later
// np-steam-pieces: downloads byte ranges of files of an older Steam build of a game the player
// owns, for the ProjectNP launcher's seasonal content (bins/launcher/src/seasonal.rs).
//
// The launcher writes one JSON request to standard input and reads one JSON event per line from
// standard output. The player logs in to Steam with a QR code scanned in the Steam mobile app
// (the helper never sees a password); the refresh token it reports lets the next run log in
// without a scan. It asks Steam for the depot's key and the build's manifest, then fetches only
// the content chunks that cover the requested ranges and writes them to "<out>/<path>.pieces"
// (format: crates/nw-client-patch/src/seasonal.rs, write_pieces). A stopped run resumes.
//
// Once Steam no longer serves the build, the manifest and the chunks come from our server's copy
// ("mirror": GET <mirror>/manifest, <mirror>/chunk/<id>, with the player's launcher token), as
// Steam sent them: encrypted, so the depot key from Steam is still needed. "archive" makes that
// copy: the manifest and each chunk as Steam sent it go into that folder.
//
// Request:  {"app":1063730,"depot":1063731,"manifest":"7466...","out":"C:\\...",
//            "refresh_token":null,"account":null,"mirror":null,"mirror_token":null,
//            "archive":null,
//            "files":[{"path":"assets/Engine.pak","size":123,"ranges":[[0,10]]}]}
// Events:   {"event":"connecting"} {"event":"qr","url":"https://s.team/q/..."}
//           {"event":"logged_in","account":"name","refresh_token":"..."}
//           {"event":"plan","chunks":N,"bytes":M} {"event":"progress","chunks":n,"bytes":m}
//           {"event":"done"} {"event":"error","message":"...","login":false}

using System.Collections.Concurrent;
using System.Text.Json;
using System.Text.Json.Serialization;
using SteamKit2;
using SteamKit2.Authentication;
using SteamKit2.CDN;

namespace NpSteamPieces;

internal sealed record FileRequest(string Path, ulong Size, List<ulong[]> Ranges);

internal sealed record Request(
    uint App,
    uint Depot,
    string Manifest,
    string Out,
    string? RefreshToken,
    string? Account,
    string? Mirror,
    string? MirrorToken,
    string? Archive,
    List<FileRequest> Files);

/// <summary>A failure to report to the launcher.</summary>
internal sealed class HelperException(string message, bool login = false) : Exception(message)
{
    public bool Login { get; } = login;
}

internal static class Program
{
    private const string Magic = "NPPIECE1";
    private const int HeaderLength = 16;
    private const int RecordHeaderLength = 12;
    private const int Parallel = 8;
    private const int Attempts = 5;
    private static readonly object OutputLock = new();

    private static readonly JsonSerializerOptions Json = new()
    {
        PropertyNamingPolicy = JsonNamingPolicy.SnakeCaseLower,
        DefaultIgnoreCondition = JsonIgnoreCondition.WhenWritingNull,
    };

    internal static void Emit(object value)
    {
        var line = JsonSerializer.Serialize(value, Json);
        lock (OutputLock)
        {
            Console.Out.WriteLine(line);
            Console.Out.Flush();
        }
    }

    private static async Task<int> Main()
    {
        try
        {
            var input = await Console.In.ReadToEndAsync();
            var request = JsonSerializer.Deserialize<Request>(input, Json)
                ?? throw new HelperException("no request");
            await Run(request);
            Program.Emit(new { Event = "done" });
            return 0;
        }
        catch (HelperException error)
        {
            Program.Emit(new { Event = "error", Message = error.Message, Login = error.Login });
            return 1;
        }
        catch (Exception error)
        {
            Program.Emit(new { Event = "error", error.Message, Login = false });
            return 1;
        }
    }

    private static async Task Run(Request request)
    {
        if (!ulong.TryParse(request.Manifest, out var manifestId))
        {
            throw new HelperException("bad manifest id");
        }
        using var mirror = Mirror.Of(request);
        using var session = new SteamSession();
        Program.Emit(new { Event = "connecting" });
        await session.LogIn(request.Account, request.RefreshToken);

        // Only Steam gives the depot's key, to accounts that own the game: without it no chunk,
        // ours included, can be read.
        var key = await session.DepotKey(request.App, request.Depot);
        IReadOnlyList<Server> servers = [];
        using var cdn = new Client(session.Client);
        DepotManifest? manifest = null;
        try
        {
            var code = await session.ManifestRequestCode(request.App, request.Depot, manifestId);
            servers = await session.Servers(request.App);
            manifest = await WithServers(servers, server =>
                cdn.DownloadManifestAsync(request.Depot, manifestId, code, server, null));
        }
        catch (HelperException) when (mirror is not null && request.Archive is null)
        {
            // Steam no longer serves the build: our copy of its manifest.
        }
        manifest ??= DepotManifest.Deserialize(await mirror!.Get("manifest"));
        // The archive's manifest goes in last, once all its chunks are there.
        byte[]? archiveManifest = null;
        if (request.Archive is not null)
        {
            Directory.CreateDirectory(Path.Combine(request.Archive, "chunks"));
            using var bytes = new MemoryStream();
            manifest.Serialize(bytes);
            archiveManifest = bytes.ToArray();
        }
        if (manifest.FilenamesEncrypted)
        {
            manifest.DecryptFilenames(key);
        }
        var byName = (manifest.Files ?? [])
            .GroupBy(file => Normalize(file.FileName))
            .ToDictionary(group => group.Key, group => group.First());

        var jobs = new List<(PieceWriter Writer, DepotManifest.ChunkData Chunk)>();
        var writers = new List<PieceWriter>();
        foreach (var file in request.Files)
        {
            if (!byName.TryGetValue(Normalize(file.Path), out var data))
            {
                throw new HelperException($"{file.Path} is not in the build's manifest");
            }
            if (data.TotalSize != file.Size)
            {
                throw new HelperException($"{file.Path} has another size in the build's manifest");
            }
            var writer = PieceWriter.Open(request.Out, file.Path, file.Size);
            writers.Add(writer);
            if (writer.Complete)
            {
                continue;
            }
            foreach (var chunk in data.Chunks)
            {
                var start = chunk.Offset;
                var end = chunk.Offset + chunk.UncompressedLength;
                var needed = file.Ranges.Any(range => start < range[1] && end > range[0]);
                if (needed && !writer.Has(start))
                {
                    jobs.Add((writer, chunk));
                }
            }
        }
        long total = jobs.Sum(job => (long)job.Chunk.CompressedLength);
        Program.Emit(new { Event = "plan", Chunks = jobs.Count, Bytes = total });

        long doneBytes = 0;
        int doneChunks = 0;
        // Once Steam's servers fail a chunk, the rest come from our copy first.
        var steamFirst = servers.Count > 0;
        await System.Threading.Tasks.Parallel.ForEachAsync(
            jobs,
            new ParallelOptions { MaxDegreeOfParallelism = Parallel },
            async (job, _) =>
            {
                var chunk = job.Chunk;
                var id = Convert.ToHexStringLower(chunk.ChunkID!);
                byte[]? raw = null;
                if (Volatile.Read(ref steamFirst) || mirror is null)
                {
                    try
                    {
                        var buffer = new byte[chunk.CompressedLength];
                        var length = await WithServers(servers, server =>
                            cdn.DownloadDepotChunkAsync(request.Depot, chunk, server, buffer, null));
                        raw = buffer.AsSpan(0, length).ToArray();
                    }
                    catch (HelperException) when (mirror is not null && request.Archive is null)
                    {
                        Volatile.Write(ref steamFirst, false);
                    }
                }
                raw ??= await mirror!.Get($"chunk/{id}");
                var plain = new byte[chunk.UncompressedLength];
                var written = DepotChunk.Process(chunk, raw, plain, key);
                if (request.Archive is not null)
                {
                    await File.WriteAllBytesAsync(Path.Combine(request.Archive, "chunks", id), raw);
                }
                job.Writer.Add(chunk.Offset, plain.AsSpan(0, written));
                var bytes = Interlocked.Add(ref doneBytes, chunk.CompressedLength);
                var chunks = Interlocked.Increment(ref doneChunks);
                Program.Emit(new { Event = "progress", Chunks = chunks, Bytes = bytes });
            });
        foreach (var writer in writers)
        {
            writer.Finish();
        }
        if (archiveManifest is not null)
        {
            var path = Path.Combine(request.Archive!, "manifest");
            await File.WriteAllBytesAsync(path + ".part", archiveManifest);
            File.Move(path + ".part", path, true);
        }
    }

    /// <summary>Tries the content servers in turn until one answers.</summary>
    private static async Task<T> WithServers<T>(IReadOnlyList<Server> servers, Func<Server, Task<T>> call)
    {
        if (servers.Count == 0)
        {
            throw new HelperException("Steam named no content server");
        }
        Exception? last = null;
        for (var attempt = 0; attempt < Attempts; attempt++)
        {
            var server = servers[(attempt + Random.Shared.Next(servers.Count)) % servers.Count];
            try
            {
                return await call(server);
            }
            catch (Exception error) when (error is HttpRequestException or SteamKitWebRequestException
                or TaskCanceledException or IOException or InvalidDataException)
            {
                last = error;
                await Task.Delay(TimeSpan.FromSeconds(attempt + 1));
            }
        }
        throw new HelperException($"Steam's content servers did not answer: {last?.Message}");
    }

    /// <summary>Our server's copy of the build's manifest and chunks, as Steam sent them.</summary>
    private sealed class Mirror : IDisposable
    {
        private readonly HttpClient _http;

        private Mirror(HttpClient http) => _http = http;

        public static Mirror? Of(Request request)
        {
            if (string.IsNullOrEmpty(request.Mirror))
            {
                return null;
            }
            var http = new HttpClient
            {
                BaseAddress = new Uri(request.Mirror.TrimEnd('/') + "/"),
                Timeout = TimeSpan.FromSeconds(60),
            };
            if (!string.IsNullOrEmpty(request.MirrorToken))
            {
                http.DefaultRequestHeaders.Authorization =
                    new System.Net.Http.Headers.AuthenticationHeaderValue("Bearer", request.MirrorToken);
            }
            return new Mirror(http);
        }

        public async Task<byte[]> Get(string path)
        {
            for (var attempt = 0; ; attempt++)
            {
                try
                {
                    return await _http.GetByteArrayAsync(path);
                }
                catch (Exception error) when (attempt < Attempts - 1
                    && error is HttpRequestException { StatusCode: not System.Net.HttpStatusCode.NotFound }
                        or TaskCanceledException)
                {
                    await Task.Delay(TimeSpan.FromSeconds(attempt + 1));
                }
                catch (Exception error) when (error is HttpRequestException or TaskCanceledException)
                {
                    throw new HelperException($"neither Steam nor the server has {path}: {error.Message}");
                }
            }
        }

        public void Dispose() => _http.Dispose();
    }

    private static string Normalize(string path) => path.Replace('\\', '/').ToLowerInvariant();

    /// <summary>One file's pieces, appended as they arrive to "&lt;path&gt;.pieces.part".</summary>
    private sealed class PieceWriter
    {
        private readonly string _final;
        private readonly string _part;
        private readonly FileStream? _stream;
        private readonly ConcurrentDictionary<ulong, bool> _have = new();
        private readonly object _lock = new();

        private PieceWriter(string final, string part, FileStream? stream, bool complete)
        {
            _final = final;
            _part = part;
            _stream = stream;
            Complete = complete;
        }

        public bool Complete { get; }

        public static PieceWriter Open(string outDir, string relative, ulong size)
        {
            if (relative.Contains("..") || Path.IsPathRooted(relative))
            {
                throw new HelperException($"bad path {relative}");
            }
            var final = Path.Combine(outDir, relative.Replace('/', Path.DirectorySeparatorChar)) + ".pieces";
            var part = final + ".part";
            Directory.CreateDirectory(Path.GetDirectoryName(final)!);
            if (File.Exists(final) && ReadSize(final) == size)
            {
                return new PieceWriter(final, part, null, true);
            }
            var stream = new FileStream(part, FileMode.OpenOrCreate, FileAccess.ReadWrite, FileShare.Read);
            var writer = new PieceWriter(final, part, stream, false);
            writer.Resume(size);
            return writer;
        }

        private static ulong? ReadSize(string path)
        {
            using var stream = File.OpenRead(path);
            var header = new byte[HeaderLength];
            if (stream.Read(header) != HeaderLength || System.Text.Encoding.ASCII.GetString(header, 0, 8) != Magic)
            {
                return null;
            }
            return BitConverter.ToUInt64(header, 8);
        }

        /// <summary>Keeps the whole records of an earlier run; starts over on another size.</summary>
        private void Resume(ulong size)
        {
            var stream = _stream!;
            var header = new byte[HeaderLength];
            var valid = stream.Length >= HeaderLength && stream.Read(header) == HeaderLength
                && System.Text.Encoding.ASCII.GetString(header, 0, 8) == Magic
                && BitConverter.ToUInt64(header, 8) == size;
            long end = HeaderLength;
            if (valid)
            {
                var record = new byte[RecordHeaderLength];
                while (stream.Position + RecordHeaderLength <= stream.Length)
                {
                    stream.ReadExactly(record);
                    var offset = BitConverter.ToUInt64(record, 0);
                    var length = BitConverter.ToUInt32(record, 8);
                    if (stream.Position + length > stream.Length)
                    {
                        break;
                    }
                    stream.Seek(length, SeekOrigin.Current);
                    _have[offset] = true;
                    end = stream.Position;
                }
            }
            else
            {
                stream.SetLength(0);
                stream.Write(System.Text.Encoding.ASCII.GetBytes(Magic));
                stream.Write(BitConverter.GetBytes(size));
            }
            stream.SetLength(end);
            stream.Seek(end, SeekOrigin.Begin);
        }

        public bool Has(ulong offset) => _have.ContainsKey(offset);

        public void Add(ulong offset, ReadOnlySpan<byte> bytes)
        {
            lock (_lock)
            {
                var stream = _stream!;
                stream.Write(BitConverter.GetBytes(offset));
                stream.Write(BitConverter.GetBytes((uint)bytes.Length));
                stream.Write(bytes);
                _have[offset] = true;
            }
        }

        public void Finish()
        {
            if (_stream is null)
            {
                return;
            }
            _stream.Flush(true);
            _stream.Dispose();
            File.Move(_part, _final, overwrite: true);
        }
    }
}

/// <summary>A connection to Steam, logged in as the player.</summary>
internal sealed class SteamSession : IDisposable
{
    private readonly CallbackManager _manager;
    private readonly SteamUser _user;
    private readonly SteamApps _apps;
    private readonly SteamContent _content;
    private readonly CancellationTokenSource _stop = new();
    private readonly Task _pump;
    private TaskCompletionSource _connected = new(TaskCreationOptions.RunContinuationsAsynchronously);
    private TaskCompletionSource<SteamUser.LoggedOnCallback> _loggedOn =
        new(TaskCreationOptions.RunContinuationsAsynchronously);

    public SteamSession()
    {
        Client = new SteamClient();
        _manager = new CallbackManager(Client);
        _user = Client.GetHandler<SteamUser>()!;
        _apps = Client.GetHandler<SteamApps>()!;
        _content = Client.GetHandler<SteamContent>()!;
        _manager.Subscribe<SteamClient.ConnectedCallback>(_ => _connected.TrySetResult());
        _manager.Subscribe<SteamClient.DisconnectedCallback>(_ =>
        {
            var error = new HelperException("Steam closed the connection");
            _connected.TrySetException(error);
            _loggedOn.TrySetException(error);
        });
        _manager.Subscribe<SteamUser.LoggedOnCallback>(callback => _loggedOn.TrySetResult(callback));
        _pump = Task.Run(() =>
        {
            while (!_stop.IsCancellationRequested)
            {
                _manager.RunWaitCallbacks(TimeSpan.FromMilliseconds(200));
            }
        });
    }

    public SteamClient Client { get; }

    private async Task Connect()
    {
        _connected = new TaskCompletionSource(TaskCreationOptions.RunContinuationsAsynchronously);
        _loggedOn = new TaskCompletionSource<SteamUser.LoggedOnCallback>(TaskCreationOptions.RunContinuationsAsynchronously);
        Client.Connect();
        try
        {
            await _connected.Task.WaitAsync(TimeSpan.FromSeconds(30));
        }
        catch (TimeoutException)
        {
            throw new HelperException("Steam did not answer");
        }
    }

    /// <summary>Logs in with the saved token, else with a QR code the player scans.</summary>
    public async Task LogIn(string? account, string? refreshToken)
    {
        await Connect();
        if (!string.IsNullOrEmpty(account) && !string.IsNullOrEmpty(refreshToken))
        {
            var result = await LogOn(account, refreshToken);
            if (result == EResult.OK)
            {
                Program.Emit(new { Event = "logged_in", Account = account });
                return;
            }
            // An expired or revoked token: log in again with a code.
            Client.Disconnect();
            await Task.Delay(TimeSpan.FromSeconds(1));
            await Connect();
        }
        var auth = await Client.Authentication.BeginAuthSessionViaQRAsync(new AuthSessionDetails
        {
            DeviceFriendlyName = "ProjectNP launcher",
            IsPersistentSession = true,
        });
        auth.ChallengeURLChanged = () => Program.Emit(new { Event = "qr", Url = auth.ChallengeURL });
        Program.Emit(new { Event = "qr", Url = auth.ChallengeURL });
        AuthPollResult poll;
        try
        {
            poll = await auth.PollingWaitForResultAsync();
        }
        catch (AuthenticationException error)
        {
            throw new HelperException($"Steam login failed: {error.Result}", login: true);
        }
        var logOn = await LogOn(poll.AccountName, poll.RefreshToken);
        if (logOn != EResult.OK)
        {
            throw new HelperException($"Steam login failed: {logOn}", login: true);
        }
        Program.Emit(new { Event = "logged_in", Account = poll.AccountName, poll.RefreshToken });
    }

    private async Task<EResult> LogOn(string account, string token)
    {
        _user.LogOn(new SteamUser.LogOnDetails
        {
            Username = account,
            AccessToken = token,
            ShouldRememberPassword = true,
        });
        try
        {
            var callback = await _loggedOn.Task.WaitAsync(TimeSpan.FromSeconds(30));
            return callback.Result;
        }
        catch (TimeoutException)
        {
            return EResult.Timeout;
        }
        catch (HelperException)
        {
            return EResult.NoConnection;
        }
    }

    public async Task<byte[]> DepotKey(uint app, uint depot)
    {
        var key = await _apps.GetDepotDecryptionKey(depot, app).ToTask().WaitAsync(TimeSpan.FromSeconds(60));
        if (key.Result != EResult.OK)
        {
            throw new HelperException(
                key.Result == EResult.AccessDenied
                    ? "this Steam account does not own the game"
                    : $"Steam refused the depot key: {key.Result}",
                login: key.Result == EResult.AccessDenied);
        }
        return key.DepotKey;
    }

    public async Task<ulong> ManifestRequestCode(uint app, uint depot, ulong manifest)
    {
        var code = await _content.GetManifestRequestCode(depot, app, manifest, "public").WaitAsync(TimeSpan.FromSeconds(60));
        if (code == 0)
        {
            throw new HelperException("Steam did not grant the older build's manifest");
        }
        return code;
    }

    public async Task<IReadOnlyList<Server>> Servers(uint app)
    {
        var servers = await _content.GetServersForSteamPipe().WaitAsync(TimeSpan.FromSeconds(60));
        var usable = servers
            .Where(server => server.Type is "SteamCache" or "CDN")
            .Where(server => server.AllowedAppIds is not { Length: > 0 } || server.AllowedAppIds.Contains(app))
            .OrderBy(server => server.WeightedLoad)
            .Take(8)
            .ToList();
        if (usable.Count == 0)
        {
            throw new HelperException("Steam named no content server");
        }
        return usable;
    }

    public void Dispose()
    {
        try
        {
            _user.LogOff();
            Client.Disconnect();
        }
        catch (Exception)
        {
            // Closing anyway.
        }
        _stop.Cancel();
        _pump.Wait(TimeSpan.FromSeconds(2));
        _stop.Dispose();
    }
}
