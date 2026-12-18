#[path = "../build_support/candidate_cap.rs"]
mod candidate_cap;

use candidate_cap::{PREFIX, capped, include_prefix};

#[test]
fn a_source_without_a_query_loop_has_no_capped_build() {
    assert_eq!(capped("float4 main() : SV_Target { return 0; }\n", PREFIX), Ok(None));
}

#[test]
fn each_trace_resets_its_count_and_each_proceed_stops_at_the_cap() {
    let source = "\
void f()
{
    RayQuery<0> rq;
    rq.TraceRayInline(scene, 0u, 255u, ray);
    // rq.Proceed() in a comment stays as it is
    while (rq.Proceed())
    {
        bool more = _q1.Proceed(); // _q1.Proceed() here too
    }
}
";
    let out = capped(source, PREFIX).unwrap().unwrap();
    assert!(out.starts_with("// Host candidate stop"));
    assert!(out.contains("static uint larp_cand_rq;\n"));
    assert!(out.contains("static uint larp_cand__q1;\n"));
    assert!(out.contains("    larp_cand_rq = 0u; rq.TraceRayInline(scene, 0u, 255u, ray);\n"));
    assert!(out.contains("    while ((larp_cand_rq++ < 4095u && rq.Proceed()))\n"));
    assert!(out.contains("bool more = (larp_cand__q1++ < 4095u && _q1.Proceed()); // _q1.Proceed() here too\n"));
    assert!(out.contains("    // rq.Proceed() in a comment stays as it is\n"));
}

#[test]
fn a_trace_under_a_braceless_if_is_refused() {
    let source = "if (hit)\n    rq.TraceRayInline(scene, 0u, 255u, ray);\nwhile (rq.Proceed()) {}\n";
    assert!(capped(source, PREFIX).unwrap_err().contains("does not start a statement"));
}

#[test]
fn an_include_counts_apart_from_its_includer() {
    let prefix = include_prefix("trace_shadow_rays");
    assert_eq!(prefix, "larp_cand_trace_shadow_rays_");
    let out = capped("q.TraceRayInline(s, 0u, 1u, r);\nwhile (q.Proceed()) {}\n", &prefix).unwrap().unwrap();
    assert!(out.contains("static uint larp_cand_trace_shadow_rays_q;"));
}

#[test]
fn crlf_lines_keep_their_endings() {
    let out = capped("q.TraceRayInline(s, 0u, 1u, r);\r\nwhile (q.Proceed())\r\n{\r\n}\r\n", PREFIX).unwrap().unwrap();
    assert!(out.contains("larp_cand_q = 0u; q.TraceRayInline(s, 0u, 1u, r);\r\n"));
    assert!(out.contains("while ((larp_cand_q++ < 4095u && q.Proceed()))\r\n"));
}
