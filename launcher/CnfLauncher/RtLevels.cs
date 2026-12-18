using System.Collections.Generic;

namespace CnfLauncher {

/// <summary>
/// The ray tracing level selector: one level on the twelve ray-tracing rows of the game's locked untested
/// page, as larp-more-better's launcher "All ray tracing" row sets them (the quality rows take the level,
/// the two switches are off at Low and on above, the screen-space shadow quality takes 0, 1 or 2).
/// Default puts every row back to what the active profile holds, or to the title's own value. A lower level
/// costs less VRAM and GPU time; the values are not measured. A Rust test in crates/larp-game checks every
/// value below against its setting.
/// </summary>
internal static class RtLevels
{
    public static readonly string[] Ids = { "default", "low", "medium", "high" };

    private static readonly Dictionary<string, string> Low = new()
    {
            ["bvh_quality"] = "low",
            ["rt_directional_shadows"] = "low",
            ["rt_local_shadows"] = "low",
            ["rt_lod_light_shadows"] = "off",
            ["rt_dynamic_shadows"] = "off",
            ["global_illumination_quality"] = "low",
            ["reflection_quality"] = "low",
            ["mirror_quality"] = "low",
            ["directional_shadow_quality"] = "low",
            ["local_shadow_quality"] = "low",
            ["shadow_soft_shadows"] = "low",
            ["directional_screen_space_shadow_quality"] = "0",
    };

    private static readonly Dictionary<string, string> Medium = new()
    {
            ["bvh_quality"] = "medium",
            ["rt_directional_shadows"] = "medium",
            ["rt_local_shadows"] = "medium",
            ["rt_lod_light_shadows"] = "on",
            ["rt_dynamic_shadows"] = "on",
            ["global_illumination_quality"] = "medium",
            ["reflection_quality"] = "medium",
            ["mirror_quality"] = "medium",
            ["directional_shadow_quality"] = "medium",
            ["local_shadow_quality"] = "medium",
            ["shadow_soft_shadows"] = "medium",
            ["directional_screen_space_shadow_quality"] = "1",
    };

    private static readonly Dictionary<string, string> High = new()
    {
            ["bvh_quality"] = "high",
            ["rt_directional_shadows"] = "high",
            ["rt_local_shadows"] = "high",
            ["rt_lod_light_shadows"] = "on",
            ["rt_dynamic_shadows"] = "on",
            ["global_illumination_quality"] = "high",
            ["reflection_quality"] = "high",
            ["mirror_quality"] = "high",
            ["directional_shadow_quality"] = "high",
            ["local_shadow_quality"] = "high",
            ["shadow_soft_shadows"] = "high",
            ["directional_screen_space_shadow_quality"] = "2",
    };

    /// <summary>The rows a level sets; empty for Default (or an unknown id).</summary>
    public static IReadOnlyDictionary<string, string> Values(string id) => id switch
    {
        "low" => Low,
        "medium" => Medium,
        "high" => High,
        _ => new Dictionary<string, string>(),
    };

    /// <summary>All twelve rows, for Default to put back.</summary>
    public static IEnumerable<string> Keys => Low.Keys;
}

}
