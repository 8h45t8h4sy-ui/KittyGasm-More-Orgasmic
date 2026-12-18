using System;
using System.Collections.Generic;
using System.ComponentModel;
using System.Linq;
using System.Runtime.InteropServices;
using Microsoft.Win32.SafeHandles;

namespace CnfLauncher {
public static class CorePlacement {
    public sealed class Cpu {
        public ushort Group;
        public byte Logical, Core, Class;
    }
    [StructLayout(LayoutKind.Sequential)]
    private struct GroupAffinity {
        public UIntPtr Mask;
        public ushort Group, Reserved1, Reserved2, Reserved3;
    }
    [DllImport("kernel32", SetLastError=true)]
    private static extern bool GetSystemCpuSetInformation(IntPtr data, uint bytes, out uint needed, IntPtr process, uint flags);
    [DllImport("kernel32")] private static extern IntPtr GetCurrentProcess();
    [DllImport("kernel32", SetLastError=true)] private static extern SafeFileHandle CreateJobObject(IntPtr attributes, IntPtr name);
    [DllImport("kernel32", SetLastError=true)] private static extern bool SetInformationJobObject(SafeFileHandle job, int kind, [In] GroupAffinity[] groups, uint bytes);
    [DllImport("kernel32", SetLastError=true)] private static extern bool AssignProcessToJobObject(SafeFileHandle job, IntPtr process);
    public static Cpu[] Read() {
        uint size;
        GetSystemCpuSetInformation(IntPtr.Zero, 0, out size, GetCurrentProcess(), 0);
        if (size == 0) throw new Win32Exception();
        var buffer = Marshal.AllocHGlobal(checked((int)size));
        try {
            uint used;
            if (!GetSystemCpuSetInformation(buffer, size, out used, GetCurrentProcess(), 0)) throw new Win32Exception();
            var cpus = new List<Cpu>();
            for (int pos = 0; pos < used;) {
                var row = IntPtr.Add(buffer, pos);
                int len = Marshal.ReadInt32(row);
                if (len < 8 || pos + (long)len > used) throw new InvalidOperationException("Invalid Windows CPU topology.");
                if (len >= 20 && Marshal.ReadInt32(row, 4) == 0) {
                    byte flags = Marshal.ReadByte(row, 19);
                    if ((flags & 2) == 0 || (flags & 4) != 0)
                        cpus.Add(new Cpu { Group=(ushort)Marshal.ReadInt16(row,12), Logical=Marshal.ReadByte(row,14),
                            Core=Marshal.ReadByte(row,15), Class=Marshal.ReadByte(row,18) });
                }
                pos += len;
            }
            if (cpus.Count == 0) throw new InvalidOperationException("No available CPU sets.");
            return cpus.ToArray();
        } finally { Marshal.FreeHGlobal(buffer); }
    }
    public static Cpu[] Select(Cpu[] cpus, int percent) {
        if (percent < 0 || percent > 100 || percent % 25 != 0) throw new ArgumentOutOfRangeException("percent");
        var top = cpus.Max(c => c.Class);
        var lower = cpus.Where(c => c.Class < top).GroupBy(c => new { c.Group, c.Core })
            .OrderByDescending(g => g.Max(c => c.Class)).ThenBy(g => g.Key.Group).ThenBy(g => g.Key.Core).ToArray();
        return cpus.Where(c => c.Class == top).Concat(lower.Take((lower.Length * percent + 99) / 100).SelectMany(g => g)).ToArray();
    }
    public static int Physical(IEnumerable<Cpu> cpus) {
        return cpus.Select(c => new { c.Group, c.Core }).Distinct().Count();
    }
    // A job applied to the launch shell also covers child and restarted game processes.
    public static SafeFileHandle Apply(int percent) {
        var chosen = Select(Read(), percent);
        var groups = chosen.GroupBy(c => c.Group).Select(g => new GroupAffinity {
            Group=g.Key, Mask=new UIntPtr(g.Aggregate(0UL, (mask,c) => mask | (1UL << c.Logical)))
        }).ToArray();
        var job = CreateJobObject(IntPtr.Zero, IntPtr.Zero);
        try {
            if (job.IsInvalid || !SetInformationJobObject(job, 14, groups, checked((uint)(groups.Length * Marshal.SizeOf(typeof(GroupAffinity)))))
                || !AssignProcessToJobObject(job, GetCurrentProcess())) throw new Win32Exception();
            return job;
        } catch { job.Dispose(); throw; }
    }
}
}
