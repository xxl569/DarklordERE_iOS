shader_type canvas_item;

// Metal / GLES3 (gl_compatibility) 兼容转场着色器
// mode = 0: 全屏 Crossfade（平滑衰减旧帧不透明度）
// mode = 1: RuleMaskFade（依据规则图灰度阈值渐显新舞台、淡出旧帧）

uniform int mode = 0;
uniform float progress : hint_range(0.0, 1.0) = 1.0;
uniform float softness : hint_range(0.01, 0.5) = 0.12;
uniform sampler2D rule_tex : filter_linear, repeat_disable;

void fragment() {
	vec4 old_col = texture(TEXTURE, UV);
	float alpha_factor = 1.0 - clamp(progress, 0.0, 1.0);

	if (mode == 1) {
		float rule_v = texture(rule_tex, UV).r;
		float edge = clamp(progress, 0.0, 1.0) * (1.0 + softness) - softness;
		// rule_v 低于阈值处逐渐透明露出底层新画面，高于阈值处保留旧帧
		alpha_factor = smoothstep(edge, edge + softness, rule_v);
	}

	COLOR = vec4(old_col.rgb, old_col.a * alpha_factor);
}
