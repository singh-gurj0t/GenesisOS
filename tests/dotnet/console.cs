// Checks that a .NET program runs on Genesis OS (through Wine and Wine
// Mono, or with modern .NET's own runtime): files, exceptions (the
// processor's own among them), threads, and the garbage collector while
// other threads are busy. Prints a line for each check, then PASS or FAIL
// (also its exit code), and how long each part took.
//
//   csc /nologo /platform:x64 /optimize+ /out:console64.exe console.cs
//
// (csc.exe comes with Windows, in Microsoft.NET\Framework64\v4.0.30319.
// It knows C# 5, so nothing newer here.)
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.IO;
using System.Linq;
using System.Runtime.CompilerServices;
using System.Text;
using System.Threading;
using System.Threading.Tasks;

static class Program
{
    static int failed;

    static void Check(bool ok, string what)
    {
        Console.WriteLine((ok ? "  ok    " : "  FAIL  ") + what);
        if (!ok) failed++;
    }

    static void Part(string name, Action part)
    {
        Stopwatch watch = Stopwatch.StartNew();
        Console.WriteLine(name + ":");
        try { part(); }
        catch (Exception e) { Check(false, name + " threw " + e); }
        Console.WriteLine("  (" + watch.ElapsedMilliseconds + " ms)");
    }

    static int Main(string[] args)
    {
        double start = (DateTime.Now - Process.GetCurrentProcess().StartTime).TotalMilliseconds;
        Console.WriteLine("A .NET program: runtime " + Environment.Version + ", " + (IntPtr.Size * 8) + "-bit, "
            + Environment.OSVersion + ", " + Environment.ProcessorCount + " processors, Main after " + (int)start + " ms");
        Type mono = Type.GetType("Mono.Runtime");
        if (mono != null)
        {
            var name = mono.GetMethod("GetDisplayName", System.Reflection.BindingFlags.NonPublic | System.Reflection.BindingFlags.Static);
            Console.WriteLine("Mono " + name.Invoke(null, null));
        }
        Part("Files", Files);
        Part("Exceptions", Exceptions);
        Part("Threads", Threads);
        Part("Garbage collection", Collections);
        Console.WriteLine("Memory: " + Process.GetCurrentProcess().WorkingSet64 / 1048576 + " MiB in use, "
            + GC.CollectionCount(0) + " collections (" + GC.CollectionCount(GC.MaxGeneration) + " whole)");
        Console.WriteLine(failed == 0 ? "PASS" : "FAIL (" + failed + ")");
        return failed == 0 ? 0 : 1;
    }

    static void Files()
    {
        string folder = Path.Combine(Path.GetTempPath(), "genesis-dotnet");
        if (Directory.Exists(folder)) Directory.Delete(folder, true);
        Directory.CreateDirectory(Path.Combine(folder, "inner"));
        string text = Path.Combine(folder, "text.txt");
        File.WriteAllText(text, "first line\r\nsecond, with ä and 日本\r\n", Encoding.UTF8);
        File.AppendAllText(text, "third\r\n");
        string[] lines = File.ReadAllLines(text);
        Check(lines.Length == 3 && lines[1] == "second, with ä and 日本", "text written, added to and read back (" + lines.Length + " lines)");

        byte[] bytes = new byte[3 * 1024 * 1024 + 17];
        new Random(1).NextBytes(bytes);
        string big = Path.Combine(folder, "inner", "big.bin");
        using (FileStream file = new FileStream(big, FileMode.Create, FileAccess.ReadWrite))
        {
            file.Write(bytes, 0, bytes.Length);
            file.Seek(1000, SeekOrigin.Begin);
            file.WriteByte(42);
            bytes[1000] = 42;
            file.Seek(0, SeekOrigin.Begin);
            byte[] back = new byte[bytes.Length];
            int got = 0, n;
            while ((n = file.Read(back, got, back.Length - got)) > 0) got += n;
            Check(got == bytes.Length && back.SequenceEqual(bytes), "3 MiB written, changed in the middle and read back through one stream");
        }
        Check(new FileInfo(big).Length == bytes.Length && File.ReadAllBytes(big).SequenceEqual(bytes), "and again, opened afresh");
        File.Move(text, Path.Combine(folder, "moved.txt"));
        string[] all = Directory.GetFiles(folder, "*", SearchOption.AllDirectories).Select(Path.GetFileName).OrderBy(f => f, StringComparer.Ordinal).ToArray();
        Check(string.Join(" ", all) == "big.bin moved.txt", "renamed, and listed: " + string.Join(" ", all));
        bool missing = false;
        try { File.ReadAllText(text); } catch (FileNotFoundException) { missing = true; }
        Check(missing, "a file that isn't there: FileNotFoundException");
        Directory.Delete(folder, true);
        Check(!Directory.Exists(folder), "folder deleted, with what's in it");
    }

    class Node { public Node Left, Right; public int Value; }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int ValueOf(Node node) { return node.Value; }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Divide(int a, int b) { return a / b; }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static int Deep(int depth, List<int> finallies)
    {
        try
        {
            if (depth == 0) throw new InvalidOperationException("from the bottom");
            return Deep(depth - 1, finallies) + 1;
        }
        finally { finallies.Add(depth); }
    }

    static void Exceptions()
    {
        List<int> finallies = new List<int>();
        string caught = null;
        try { Deep(50, finallies); } catch (InvalidOperationException e) { caught = e.Message; }
        Check(caught == "from the bottom" && finallies.SequenceEqual(Enumerable.Range(0, 51)), "thrown through 51 calls, each one's finally run in order");

        // The processor's own faults, which the runtime turns into exceptions.
        int nulls = 0, zeros = 0;
        for (int i = 0; i < 1000; i++)
        {
            try { ValueOf(null); } catch (NullReferenceException) { nulls++; }
            try { Divide(i, 0); } catch (DivideByZeroException) { zeros++; }
        }
        Check(nulls == 1000 && zeros == 1000, "NullReferenceException " + nulls + " times, DivideByZeroException " + zeros + " times");

        int thrown = 0;
        Thread[] threads = Enumerable.Range(0, 4).Select(t => new Thread(() =>
        {
            for (int i = 0; i < 500; i++)
                try { ValueOf(null); } catch (NullReferenceException) { Interlocked.Increment(ref thrown); }
        })).ToArray();
        foreach (Thread t in threads) t.Start();
        foreach (Thread t in threads) t.Join();
        Check(thrown == 2000, "and on 4 threads at once, " + thrown);
    }

    static void Threads()
    {
        object gate = new object();
        int count = 0;
        Thread[] threads = Enumerable.Range(0, 8).Select(t => new Thread(() =>
        {
            for (int i = 0; i < 20000; i++) lock (gate) count++;
        })).ToArray();
        foreach (Thread t in threads) t.Start();
        foreach (Thread t in threads) t.Join();
        Check(count == 160000, "8 threads count under a lock: " + count);

        // Two threads taking turns.
        int turn = 0, turns = 0;
        ThreadStart player = () =>
        {
            int me = Thread.CurrentThread.Name == "ping" ? 0 : 1;
            for (int i = 0; i < 1000; i++)
                lock (gate)
                {
                    while (turn != me) Monitor.Wait(gate);
                    turns++;
                    turn = 1 - me;
                    Monitor.PulseAll(gate);
                }
        };
        Thread ping = new Thread(player) { Name = "ping" }, pong = new Thread(player) { Name = "pong" };
        ping.Start(); pong.Start(); ping.Join(); pong.Join();
        Check(turns == 2000, "two take turns (Monitor.Wait and PulseAll): " + turns);

        long sum = 0;
        Parallel.For(0, 1000, i => Interlocked.Add(ref sum, i));
        int answers = Task.WhenAll(Enumerable.Range(0, 50).Select(i => Task.Run(() => i * 2))).Result.Sum();
        Check(sum == 499500 && answers == 2450, "the thread pool: Parallel.For (" + sum + "), 50 tasks (" + answers + ")");

        using (ManualResetEvent rang = new ManualResetEvent(false))
        using (new Timer(_ => rang.Set(), null, 50, Timeout.Infinite))
            Check(rang.WaitOne(20000), "a timer rings");
    }

    static Node Tree(int depth, int value)
    {
        if (depth == 0) return null;
        return new Node { Value = value, Left = Tree(depth - 1, value * 2), Right = Tree(depth - 1, value * 2 + 1) };
    }

    static long Sum(Node node) { return node == null ? 0 : node.Value + Sum(node.Left) + Sum(node.Right); }

    class Finalized
    {
        public static int Count;
        ~Finalized() { Interlocked.Increment(ref Count); }
    }

    [MethodImpl(MethodImplOptions.NoInlining)]
    static WeakReference Drop()
    {
        for (int i = 0; i < 1000; i++) new Finalized();
        return new WeakReference(new byte[100]);
    }

    static volatile bool stop;

    static void Collections()
    {
        WeakReference weak = Drop();
        GC.Collect();
        GC.WaitForPendingFinalizers();
        Check(Finalized.Count >= 990 && !weak.IsAlive, "what's dropped is collected: " + Finalized.Count + " of 1000 finalized");

        // The collector stops every other thread and looks at its registers
        // and stack: threads that only calculate too, which make no system
        // calls, with values that must be there afterwards.
        stop = false;
        int wrong = 0;
        long spins = 0;
        Thread[] busy = Enumerable.Range(0, 2).Select(t => new Thread(() =>
        {
            Node mine = new Node { Value = 12345 + t };
            double x = 1.5 + t;
            long n = 0;
            ulong mixed = 1, again = 1;
            while (!stop)
            {
                for (int i = 0; i < 1000; i++) { mixed = mixed * 6364136223846793005UL + 1442695040888963407UL; x = x * 1.000001 / 1.000001; }
                for (int i = 0; i < 1000; i++) again = again * 6364136223846793005UL + 1442695040888963407UL;
                if (mixed != again || Math.Abs(x - 1.5 - t) > 0.001 || mine.Value != 12345 + t) Interlocked.Increment(ref wrong);
                n++;
            }
            Interlocked.Add(ref spins, n);
        })).ToArray();
        foreach (Thread t in busy) t.Start();

        Node kept = Tree(16, 1);
        long sum = Sum(kept);
        int bad = 0;
        long bytes = 0;
        Thread[] makers = Enumerable.Range(0, 3).Select(t => new Thread(() =>
        {
            Random random = new Random(t);
            Dictionary<int, string> mine = new Dictionary<int, string>();
            for (int i = 0; i < 40000; i++)
            {
                int key = random.Next(500);
                string old;
                if (mine.TryGetValue(key, out old) && old != "value " + key) Interlocked.Increment(ref bad);
                mine[key] = "value " + key;
                byte[] junk = new byte[random.Next(4000)];
                Interlocked.Add(ref bytes, junk.Length);
                if (i % 2000 == 0 && Sum(Tree(10, 1)) != 523776) Interlocked.Increment(ref bad);
            }
        })).ToArray();
        int before = GC.CollectionCount(0);
        Stopwatch watch = Stopwatch.StartNew();
        foreach (Thread t in makers) t.Start();
        foreach (Thread t in makers) t.Join();
        long made = watch.ElapsedMilliseconds;
        for (int i = 0; i < 20; i++) GC.Collect();
        long whole = watch.ElapsedMilliseconds - made;
        stop = true;
        foreach (Thread t in busy) t.Join();
        Check(bad == 0 && Sum(kept) == sum, "3 threads made " + bytes / 1048576 + " MiB of garbage in " + made + " ms ("
            + (GC.CollectionCount(0) - before) + " collections), and what's kept is whole");
        Check(wrong == 0 && spins > 0, "2 threads calculated all the while, undisturbed (" + spins + " rounds)");
        Check(true, "20 whole collections while they did: " + whole + " ms");
        GC.KeepAlive(kept);
    }
}
