using System.Collections.Generic;

namespace CnfLauncher {

/// <summary>
/// One of the launcher's five profiles: what it sets on the launcher's own controls and which of the
/// game's settings (the locked "untested" page of F10) it writes into settings.ini. Values are the
/// ones of larp-more-better's launcher presets of the same name, mapped onto our setting names and
/// choices (a Rust test in crates/larp-game checks every value below against its setting).
/// </summary>
internal sealed class LauncherProfile
{
    public required string Id { get; init; }
    public required string Label { get; init; }
    /// <summary>"series-s" or "series-x".</summary>
    public required string Console { get; init; }
    /// <summary>"monitor" (the recommendation for the display) or one of the resolution tags.</summary>
    public required string Resolution { get; init; }
    public required string FrameRate { get; init; }
    /// <summary>The upscaler mode: the family (DLSS or FSR) follows the GPU as the Auto button chooses it.</summary>
    public required string UpscalerMode { get; init; }
    /// <summary>Frame generation 2x, where the GPU's family has one.</summary>
    public required bool FrameGen { get; init; }
    /// <summary>settings.ini upscaler_sharpening.</summary>
    public required string Sharpening { get; init; }
    /// <summary>settings.ini [untested]: our names and their choices.</summary>
    public required IReadOnlyDictionary<string, string> Untested { get; init; }
}

internal static class LauncherProfiles
{
    public static readonly LauncherProfile[] All =
    {
        new()
        {
            Id = "low-end", Label = "Low-End (6 GB)", Console = "series-s", Resolution = "1920x1080", FrameRate = "30",
            UpscalerMode = "performance", FrameGen = false, Sharpening = "0.2",
            Untested = new Dictionary<string, string> { },
        },
        new()
        {
            Id = "series-s", Label = "Series S (8–12 GB)", Console = "series-s", Resolution = "2560x1440", FrameRate = "30",
            UpscalerMode = "balanced", FrameGen = true, Sharpening = "0.2",
            Untested = new Dictionary<string, string> { },
        },
        new()
        {
            Id = "series-x", Label = "Series X (12–16 GB)", Console = "series-x", Resolution = "2560x1440", FrameRate = "30",
            UpscalerMode = "quality", FrameGen = true, Sharpening = "off",
            Untested = new Dictionary<string, string> { },
        },
        new()
        {
            Id = "ps5-pro", Label = "PS5 Pro (Recommended)", Console = "series-x", Resolution = "monitor", FrameRate = "60",
            UpscalerMode = "quality", FrameGen = true, Sharpening = "off",
            Untested = new Dictionary<string, string> {
                ["lighting_quality"] = "high",
                ["particle_quality"] = "high",
                ["subsurface_scatter_quality"] = "high",
                ["tessellation"] = "high",
                ["texture_quality"] = "high",
                ["volumetrics_quality"] = "medium",
                ["water_quality"] = "high",
                ["damage_models_enabled"] = "on",
                ["decal_quality"] = "high",
                ["decoration_texture_shift"] = "0",
                ["deepsurface_quality"] = "high",
                ["fur_display_quality"] = "high",
                ["hair_gpu_memory_budget"] = "high",
                ["hair_simulation_quality"] = "high",
                ["texture_streaming_quality"] = "medium",
                ["people_texture_limit"] = "high",
                ["people_props_texture_limit"] = "high",
                ["pom_quality"] = "high",
                ["shadow_alpha_shadow_quality"] = "high",
                ["shadow_alpha_tinted_shadows"] = "on",
                ["shadow_grass_shadows"] = "high",
                ["shadow_long_shadows"] = "on",
                ["shadow_particle_shadows"] = "on",
                ["tree_tessellation_enabled"] = "off",
                ["vehicle_texture_limit"] = "ultra",
                ["vehicle_hd_count"] = "2",
                ["volumetrics_lighting_quality"] = "medium",
                ["volumetrics_raymarch_resolution_unclamped"] = "on",
                ["water_lighting_quality"] = "high",
                ["water_simulation_quality"] = "high",
                ["water_surface_wave_sim_quality"] = "high",
                ["weapon_texture_limit"] = "medium",
                ["map_msaa"] = "on",
                ["vrs_enabled"] = "off",
                ["timecycle_quality"] = "medium",
                ["bvh_quality"] = "ultra",
                ["rt_directional_shadows"] = "low",
                ["rt_lod_light_shadows"] = "on",
                ["rt_dynamic_shadows"] = "on",
                ["global_illumination_quality"] = "high",
                ["reflection_quality"] = "high",
                ["mirror_quality"] = "high",
                ["directional_shadow_quality"] = "high",
                ["local_shadow_quality"] = "high",
                ["shadow_soft_shadows"] = "high",
                ["directional_screen_space_shadow_quality"] = "2",
            },
        },
        new()
        {
            Id = "cinematic", Label = "Cinematic (4K)", Console = "series-x", Resolution = "3840x2160", FrameRate = "30",
            UpscalerMode = "balanced", FrameGen = true, Sharpening = "0.2",
            Untested = new Dictionary<string, string> {
                ["particle_quality"] = "ultra",
                ["subsurface_scatter_quality"] = "ultra",
                ["tessellation"] = "ultra",
                ["texture_quality"] = "ultra",
                ["volumetrics_quality"] = "ultra",
                ["water_quality"] = "high",
                ["alpha_transmission"] = "ultra",
                ["damage_models_enabled"] = "on",
                ["decal_quality"] = "ultra",
                ["deepsurface_quality"] = "ultra",
                ["fur_display_quality"] = "ultra",
                ["hair_gpu_memory_budget"] = "ultra",
                ["hair_simulation_quality"] = "ultra",
                ["texture_distance_all"] = "4",
                ["texture_distance_high_mat"] = "1",
                ["texture_distance_medium_mat"] = "2",
                ["texture_distance_low_mat"] = "2",
                ["texture_distance_buildings"] = "2",
                ["texture_distance_objects"] = "2",
                ["texture_distance_hd_models"] = "4",
                ["texture_distance_lone_hd"] = "4",
                ["texture_distance_distant"] = "8",
                ["texture_distance_far_1"] = "16",
                ["texture_distance_far_2"] = "32",
                ["texture_distance_far_3"] = "64",
                ["texture_distance_far_4"] = "128",
                ["small_cull_threshold"] = "4",
                ["texture_upgrades_a_frame"] = "40",
                ["texture_streaming_quality"] = "ultra",
                ["people_texture_limit"] = "ultra",
                ["people_props_texture_limit"] = "ultra",
                ["pom_quality"] = "ultra",
                ["shadow_alpha_shadow_quality"] = "ultra",
                ["shadow_grass_shadows"] = "ultra",
                ["shadow_long_shadows"] = "on",
                ["shadow_particle_shadows"] = "on",
                ["ssro_sample_count"] = "8",
                ["tree_tessellation_enabled"] = "off",
                ["vehicle_lod_bias"] = "-0.5",
                ["vehicle_texture_limit"] = "ultra",
                ["vehicle_hd_count"] = "8",
                ["volumetrics_lighting_quality"] = "ultra",
                ["volumetrics_raymarch_resolution_unclamped"] = "on",
                ["water_lighting_quality"] = "ultra",
                ["water_simulation_quality"] = "ultra",
                ["water_surface_wave_sim_quality"] = "ultra",
                ["water_tessellation_quality"] = "ultra",
                ["weapon_texture_limit"] = "ultra",
                ["vrs_enabled"] = "off",
                ["timecycle_quality"] = "ultra",
                ["texture_level_bias"] = "0",
                ["directional_shadow_quality"] = "ultra",
                ["local_shadow_quality"] = "ultra",
                ["shadow_soft_shadows"] = "ultra",
                ["bvh_quality"] = "ultra",
            },
        },
    };

    public static LauncherProfile? ById(string id) => System.Array.Find(All, p => p.Id == id);

    /// <summary>Every untested key any profile sets: a profile puts the ones it does not set back to the title's value.</summary>
    public static IEnumerable<string> AllUntestedKeys()
    {
        var seen = new HashSet<string>();
        foreach (var p in All)
            foreach (var k in p.Untested.Keys)
                if (seen.Add(k)) yield return k;
    }
}

}
