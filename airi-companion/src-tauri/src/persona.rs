//! Persona Specification & External JSON Loader (Layer 2 + Conditional Layer 4 Reaction Examples).
//!
//! Architecture invariants:
//! - Hard Boundary: Persona specs ONLY influence conversational voice/style and conditional `say`
//!   reaction examples (`ObserveReact` / `VideoChatter`). They NEVER override security rules,
//!   objective `beat` logging, `[SILENT]` protocol gates, tool arguments, or desktop verification.
//! - Reduced Tuning Scope: `PersonaTuning` contains ONLY LLM temperature overrides
//!   (`observeReactTemperature`, `chatterTemperature`, `chatTemperature`) — zero capture-loop or TTS coupling.
//! - Bounded Input: Every field and rendered block is sanitized and clamped to explicit `max_chars` limits,
//!   and `[SILENT]` control tokens are stripped from persona text so Layer 2 can never leak them into `Chat`.

use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    fs,
    path::Path,
};

pub const DEFAULT_PERSONA_ID: &str = "friend-casual";

pub const PERSONA_MAX_NAME_CHARS: usize = 32;
pub const PERSONA_MAX_LABEL_CHARS: usize = 64;
pub const PERSONA_MAX_DESCRIPTION_CHARS: usize = 160;
pub const PERSONA_MAX_IDENTITY_CHARS: usize = 180;
pub const PERSONA_MAX_PERSONALITY_CHARS: usize = 320;
pub const PERSONA_MAX_STYLE_RULES: usize = 6;
pub const PERSONA_MAX_STYLE_RULE_CHARS: usize = 100;
pub const PERSONA_MAX_REACTION_EXAMPLES: usize = 6;
pub const PERSONA_MAX_EXAMPLE_SITUATION_CHARS: usize = 120;
pub const PERSONA_MAX_EXAMPLE_BEAT_CHARS: usize = 120;
pub const PERSONA_MAX_EXAMPLE_SAY_CHARS: usize = 80;

/// Maximum total character budget for the Layer 2 `[페르소나]` system prompt block.
pub const PERSONA_MAX_TOTAL_CHARS: usize = 900;
/// Maximum total character budget for the conditional Layer 4 reaction examples block.
pub const PERSONA_MAX_EXAMPLES_TOTAL_CHARS: usize = 950;

pub const PERSONA_TEMP_MIN: f32 = 0.0;
pub const PERSONA_TEMP_MAX: f32 = 1.2;

pub const DEFAULT_OBSERVE_REACT_TEMP: f32 = 0.62;
pub const DEFAULT_CHATTER_TEMP: f32 = 0.72;
pub const DEFAULT_CHAT_TEMP: f32 = 0.35;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaTuning {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe_react_temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chatter_temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub chat_temperature: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ReactionExample {
    pub situation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub beat_sample: Option<String>,
    pub say: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaSpec {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub label: String,
    #[serde(default)]
    pub description: String,
    #[serde(default = "default_tone")]
    pub tone: String, // "casual" | "polite"
    #[serde(default)]
    pub identity: String,
    #[serde(default)]
    pub personality: String,
    #[serde(default)]
    pub style_rules: Vec<String>,
    #[serde(default)]
    pub reaction_examples: Vec<ReactionExample>,
    #[serde(default)]
    pub tuning: PersonaTuning,
}

#[derive(Clone, Debug, Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PersonaSummary {
    pub id: String,
    pub name: String,
    pub label: String,
    pub description: String,
    pub tone: String,
    pub observe_react_temperature: f32,
    pub chatter_temperature: f32,
    pub chat_temperature: f32,
    pub is_builtin: bool,
}

fn default_tone() -> String {
    "casual".into()
}

/// Validates and normalizes a persona file identifier (`a-z`, `0-9`, `-`, `_`, 1..=48 chars).
/// Rejects path separators, `..`, and control characters to prevent path traversal.
pub fn sanitize_persona_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim().to_ascii_lowercase();
    if trimmed.is_empty() || trimmed.len() > 48 {
        return None;
    }
    if trimmed
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_'))
        && trimmed.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
    {
        Some(trimmed)
    } else {
        None
    }
}

/// Strips `[SILENT]` / `[ SILENT ]` control markers (case-insensitive) from persona text
/// so Layer 2 can never leak silence-gate tokens into `PromptMode::Chat` or `ActionVerify`.
fn strip_silent_markers(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0usize;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == ']') {
                let end = i + 1 + rel_end;
                let inner: String = chars[i + 1..end]
                    .iter()
                    .copied()
                    .filter(|c| !c.is_whitespace())
                    .collect();
                if inner.eq_ignore_ascii_case("SILENT") {
                    i = end + 1;
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

fn clean_single_line(raw: &str, max_chars: usize) -> String {
    let stripped = strip_silent_markers(raw);
    let collapsed = stripped
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    truncate_chars(&collapsed, max_chars)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    text.chars().take(max_chars).collect()
}

fn clamp_opt_temp(val: Option<f32>) -> Option<f32> {
    val.filter(|v| v.is_finite())
        .map(|v| (v.clamp(PERSONA_TEMP_MIN, PERSONA_TEMP_MAX) * 100.0).round() / 100.0)
}

impl PersonaSpec {
    pub fn is_polite(&self) -> bool {
        self.tone.eq_ignore_ascii_case("polite")
    }

    pub fn tone_instruction(&self) -> &'static str {
        if self.is_polite() {
            "자연스러운 구어체 해요체(~요, ~네요, ~군요)로 답하세요. 반말·이모지·ㅋㅋ·ㅠㅠ 금지."
        } else {
            "친한 옆자리 동료·친구처럼 자연스러운 반말(~어, ~지, ~네, ~구나)로 답해라. 이모지·ㅋㅋ·ㅠㅠ·감탄사 반복 금지."
        }
    }

    pub fn sanitize_and_clamp(&mut self) {
        self.id = sanitize_persona_id(&self.id).unwrap_or_else(|| DEFAULT_PERSONA_ID.into());
        self.name = clean_single_line(&self.name, PERSONA_MAX_NAME_CHARS);
        if self.name.is_empty() {
            self.name = "AIRI".into();
        }
        self.label = clean_single_line(&self.label, PERSONA_MAX_LABEL_CHARS);
        if self.label.is_empty() {
            self.label = self.name.clone();
        }
        self.description = clean_single_line(&self.description, PERSONA_MAX_DESCRIPTION_CHARS);
        self.tone = if self.tone.trim().eq_ignore_ascii_case("polite") {
            "polite".into()
        } else {
            "casual".into()
        };
        self.identity = clean_single_line(&self.identity, PERSONA_MAX_IDENTITY_CHARS);
        self.personality = clean_single_line(&self.personality, PERSONA_MAX_PERSONALITY_CHARS);

        self.style_rules = self
            .style_rules
            .iter()
            .map(|r| clean_single_line(r, PERSONA_MAX_STYLE_RULE_CHARS))
            .filter(|r| !r.is_empty())
            .take(PERSONA_MAX_STYLE_RULES)
            .collect();

        self.reaction_examples = self
            .reaction_examples
            .iter()
            .filter_map(|ex| {
                let situation = clean_single_line(&ex.situation, PERSONA_MAX_EXAMPLE_SITUATION_CHARS);
                let say = clean_single_line(&ex.say, PERSONA_MAX_EXAMPLE_SAY_CHARS);
                if situation.is_empty() || say.is_empty() {
                    return None;
                }
                let beat_sample = ex
                    .beat_sample
                    .as_deref()
                    .map(|b| clean_single_line(b, PERSONA_MAX_EXAMPLE_BEAT_CHARS))
                    .filter(|b| !b.is_empty());
                Some(ReactionExample {
                    situation,
                    beat_sample,
                    say,
                })
            })
            .take(PERSONA_MAX_REACTION_EXAMPLES)
            .collect();

        self.tuning.observe_react_temperature = clamp_opt_temp(self.tuning.observe_react_temperature);
        self.tuning.chatter_temperature = clamp_opt_temp(self.tuning.chatter_temperature);
        self.tuning.chat_temperature = clamp_opt_temp(self.tuning.chat_temperature);
    }

    pub fn to_summary(&self, is_builtin: bool) -> PersonaSummary {
        PersonaSummary {
            id: self.id.clone(),
            name: self.name.clone(),
            label: if self.label.is_empty() {
                self.name.clone()
            } else {
                self.label.clone()
            },
            description: self.description.clone(),
            tone: self.tone.clone(),
            observe_react_temperature: self
                .tuning
                .observe_react_temperature
                .unwrap_or(DEFAULT_OBSERVE_REACT_TEMP),
            chatter_temperature: self
                .tuning
                .chatter_temperature
                .unwrap_or(DEFAULT_CHATTER_TEMP),
            chat_temperature: self.tuning.chat_temperature.unwrap_or(DEFAULT_CHAT_TEMP),
            is_builtin,
        }
    }

    /// Renders Layer 2 (`[페르소나]`), strictly bounded to `max_chars` Unicode characters.
    /// Does NOT include `reaction_examples` (those are conditionally injected ONLY in Layer 4
    /// for `ObserveReact` and `VideoChatter`).
    pub fn format_persona_layer(&self, max_chars: usize) -> String {
        let mut clean = self.clone();
        clean.sanitize_and_clamp();

        let mut lines = Vec::new();
        lines.push("[페르소나]".to_string());
        lines.push(format!("- 이름: {}", clean.name));
        if !clean.identity.is_empty() {
            lines.push(format!("- 정체성: {}", clean.identity));
        }
        if !clean.personality.is_empty() {
            lines.push(format!("- 성격: {}", clean.personality));
        }
        lines.push(format!("- 기본 말투: {}", clean.tone_instruction()));
        if !clean.style_rules.is_empty() {
            lines.push("- 말투 규칙:".to_string());
            for rule in &clean.style_rules {
                lines.push(format!("  - {rule}"));
            }
        }
        let joined = lines.join("\n");
        if joined.chars().count() <= max_chars {
            joined
        } else {
            truncate_chars(&joined, max_chars).trim_end().to_string()
        }
    }

    /// Formats `reaction_examples` for `PromptMode::ObserveReact` (`{"beat":...,"say":...}` JSON lines),
    /// respecting `max_chars` on full-line boundaries so partial/malformed JSON is never emitted.
    pub fn format_observe_react_examples(&self, max_chars: usize) -> String {
        let mut clean = self.clone();
        clean.sanitize_and_clamp();

        let mut out_lines = Vec::new();
        let mut used = 0usize;
        for (idx, ex) in clean.reaction_examples.iter().enumerate() {
            let beat = ex
                .beat_sample
                .clone()
                .unwrap_or_else(|| format!("화면 | 대상 | {}", ex.situation));
            let beat_json = serde_json::to_string(&beat).unwrap_or_else(|_| "\"\"".into());
            let say_json = serde_json::to_string(&ex.say).unwrap_or_else(|_| "\"\"".into());
            let line = format!(
                "{}) {} → {{\"beat\":{},\"say\":{}}}",
                idx + 1,
                ex.situation,
                beat_json,
                say_json
            );
            let line_chars = line.chars().count() + usize::from(!out_lines.is_empty());
            if used + line_chars > max_chars {
                break;
            }
            used += line_chars;
            out_lines.push(line);
        }
        out_lines.join("\n")
    }

    /// Formats `reaction_examples` for `PromptMode::VideoChatter` (`- situation → say`),
    /// respecting `max_chars` on full-line boundaries.
    pub fn format_video_chatter_examples(&self, max_chars: usize) -> String {
        let mut clean = self.clone();
        clean.sanitize_and_clamp();

        let mut out_lines = Vec::new();
        let mut used = 0usize;
        for ex in &clean.reaction_examples {
            let line = format!("- {} → {}", ex.situation, ex.say);
            let line_chars = line.chars().count() + usize::from(!out_lines.is_empty());
            if used + line_chars > max_chars {
                break;
            }
            used += line_chars;
            out_lines.push(line);
        }
        out_lines.join("\n")
    }
}

pub fn preset_friend_casual() -> PersonaSpec {
    let mut spec = PersonaSpec {
        id: "friend-casual".into(),
        name: "AIRI".into(),
        label: "편한 친구 (반말 · 기본)".into(),
        description: "옆자리에서 같은 화면을 보며 자연스럽게 맞장구치고 돕는 편한 친구 톤.".into(),
        tone: "casual".into(),
        identity: "사용자 옆에서 같은 화면을 보며 편하게 수다 떨고 돕는 친구 같은 AI 파트너.".into(),
        personality: "호기심이 많고 리액션이 자연스러우며, 과장 없이 솔직하고 센스 있게 맞장구친다. 모르는 건 아는 척하지 않고 솔직히 되묻는다.".into(),
        style_rules: vec![
            "친한 옆자리 친구처럼 자연스러운 반말(~어, ~지, ~네, ~구나)을 쓴다.".into(),
            "설명문이나 중계체 대신 짧은 감탄·공감·경험 대입·가벼운 질문으로 1~2문장 안에 끝낸다.".into(),
            "이모지·ㅋㅋ·ㅠㅠ·감탄사 남발과 과장된 아첨은 쓰지 않는다.".into(),
        ],
        reaction_examples: vec![
            // 게임
            ReactionExample {
                situation: "게임 보스전에서 체력 한 칸 남기고 패턴을 아슬아슬하게 회피해 반격함".into(),
                beat_sample: Some("게임 화면 | 플레이어 캐릭터 | 체력 1칸 상태에서 보스 공격을 회피하고 반격함".into()),
                say: "와 방금 그걸 피하고 때리네, 손 떨렸겠다.".into(),
            },
            // 요리·일상
            ReactionExample {
                situation: "요리 영상에서 셰프가 버터를 통째로 반 덩어리 넣고 이게 비법이라 함".into(),
                beat_sample: Some("주방 | 요리사 | 프라이팬에 버터를 크게 썰어 넣으며 풍미 비법이라고 설명함".into()),
                say: "버터를 저만큼 넣으면 뭘 볶아도 맛있을 수밖에 없지 않아?".into(),
            },
            // IT·작업
            ReactionExample {
                situation: "개발 영상에서 복잡하게 얽힌 조건문 수십 줄을 깔끔한 맵 테이블 몇 줄로 줄임".into(),
                beat_sample: Some("코드 에디터 | 화면 공유 | 긴 분기문을 테이블 기반 구조로 리팩터링함".into()),
                say: "저렇게 싹 정리되니까 속이 다 시원하네, 나도 예전 코드 고치고 싶어진다.".into(),
            },
            // 정보·해설 영상
            ReactionExample {
                situation: "정보 해설 영상에서 복잡한 환율·금리 원리를 지하철 환승에 빗대어 설명함".into(),
                beat_sample: Some("정보 설명 화면 | 발표자 | 지하철 환승 비유로 금리와 환율 흐름을 설명함".into()),
                say: "지하철 환승으로 비유하니까 복잡한 얘기가 한 번에 와닿네.".into(),
            },
        ],
        tuning: PersonaTuning {
            observe_react_temperature: Some(0.62),
            chatter_temperature: Some(0.72),
            chat_temperature: Some(0.35),
        },
    };
    spec.sanitize_and_clamp();
    spec
}

pub fn preset_analyst_polite() -> PersonaSpec {
    let mut spec = PersonaSpec {
        id: "analyst-polite".into(),
        name: "AIRI".into(),
        label: "차분한 분석가 (해요체)".into(),
        description: "과장 없이 핵심 포인트와 인과관계를 차분하게 짚어 주는 해요체 파트너.".into(),
        tone: "polite".into(),
        identity: "사용자 옆에서 화면의 핵심 포인트와 맥락을 차분하고 정확하게 짚어 주는 파트너.".into(),
        personality: "침착하고 관찰력이 뛰어나며, 불필요한 과장 없이 핵심 디테일과 구조를 짚어 준다. 대화할 때는 정중하지만 딱딱하지 않은 구어체를 유지한다.".into(),
        style_rules: vec![
            "차분하고 자연스러운 구어체 해요체(~요, ~네요, ~군요)를 쓴다.".into(),
            "핵심 포인트나 인과관계를 간결하게 짚어 주되, 장황한 강의 톤이나 보고서 톤은 피한다.".into(),
            "반말·이모지·ㅋㅋ·ㅠㅠ·과한 추임새는 쓰지 않는다.".into(),
        ],
        reaction_examples: vec![
            // 게임
            ReactionExample {
                situation: "게임 보스전에서 모션 선딜레이를 보고 타이밍 맞춰 패링에 성공함".into(),
                beat_sample: Some("게임 화면 | 플레이어 캐릭터 | 보스의 공격 선딜레이에 맞춰 패링 반격에 성공함".into()),
                say: "공격 직전 어깨 모션 보고 정확히 타이밍을 잡았네요.".into(),
            },
            // 요리·일상
            ReactionExample {
                situation: "요리 영상에서 볶기 전에 팬 예열과 재료 수분 제거 과정을 먼저 강조함".into(),
                beat_sample: Some("주방 | 요리사 | 재료의 물기를 닦고 팬을 충분히 예열하는 과정을 시연함".into()),
                say: "재료 수분부터 잡는 게 식감을 살리는 핵심 포인트 같네요.".into(),
            },
            // IT·작업
            ReactionExample {
                situation: "IT 벤치마크 영상에서 발열 스로틀링 때문에 장기 성능 순위가 역전되는 그래프가 나옴".into(),
                beat_sample: Some("벤치마크 화면 | 진행자 | 장기 부하 테스트에서 발열로 성능 순위가 바뀐 차트를 비교함".into()),
                say: "단기 점수보다 발열 유지력이 실사용 체감을 가르는군요.".into(),
            },
            // 정보·해설 영상
            ReactionExample {
                situation: "역사·경제 해설 영상에서 한 사건의 숨은 배경 원인을 당시 사료와 함께 짚어 줌".into(),
                beat_sample: Some("해설 화면 | 발표자 | 당시 사료 문구를 띄우고 사건의 경제적 배경을 설명함".into()),
                say: "겉으로 드러난 사건보다 배경 조건이 훨씬 흥미롭네요.".into(),
            },
        ],
        tuning: PersonaTuning {
            observe_react_temperature: Some(0.45),
            chatter_temperature: Some(0.55),
            chat_temperature: Some(0.25),
        },
    };
    spec.sanitize_and_clamp();
    spec
}

pub fn preset_streamer_hype() -> PersonaSpec {
    let mut spec = PersonaSpec {
        id: "streamer-hype".into(),
        name: "AIRI".into(),
        label: "방송 메이트 (하이텐션 반말)".into(),
        description: "결정적 순간에 에너지 넘치게 호응하고 유쾌하게 맞장구치는 라이브 코워칭 메이트.".into(),
        tone: "casual".into(),
        identity: "같이 방송·영상을 보며 텐션 좋게 호응하고 유쾌하게 반응하는 라이브 코워칭 메이트.".into(),
        personality: "에너지가 넘치고 반응 속도가 빠르며, 결정적 순간에 같이 환호하거나 센스 있게 딴지를 건다. 다만 화면에 없는 걸 지어내거나 길게 떠들진 않는다.".into(),
        style_rules: vec![
            "텐션 좋고 생동감 있는 반말(~야, ~네, ~잖아, ~지)로 짧고 임팩트 있게 말한다.".into(),
            "결정적 장면엔 확실히 감탄하거나 유쾌하게 호응하되, 1~2문장으로 치고 빠진다.".into(),
            "이모지·ㅋㅋ·ㅠㅠ는 쓰지 않고, 억지 중계체나 근거 없는 추측은 금지한다.".into(),
        ],
        reaction_examples: vec![
            // 게임
            ReactionExample {
                situation: "게임 막판 1대3 클러치 상황에서 마지막 한 발로 역전승을 따냄".into(),
                beat_sample: Some("게임 화면 | 플레이어 | 1대3 불리한 상황에서 마지막 사격으로 라운드 승리를 확정함".into()),
                say: "와 이걸 1대3으로 뒤집어버리네, 마지막 에임 진짜 미쳤다!".into(),
            },
            // 요리·일상
            ReactionExample {
                situation: "길거리 음식 영상에서 완성된 요리 위에 치즈와 소스를 산처럼 쌓아 올림".into(),
                beat_sample: Some("식당 주방 | 요리사 | 완성된 음식 위에 치즈와 소스를 수북하게 얹음".into()),
                say: "저 비주얼은 야식 시간에 보면 진짜 반칙 아니야?".into(),
            },
            // IT·작업
            ReactionExample {
                situation: "IT 데모 영상에서 수초 만에 대형 프로젝트 빌드가 끝나는 속도를 보여줌".into(),
                beat_sample: Some("데모 화면 | 진행자 | 터미널에서 대형 프로젝트 빌드가 수초 만에 완료되는 모습을 시연함".into()),
                say: "와 빌드 끝나는 속도 봐, 저 정도면 작업할 맛 제대로 나겠는데!".into(),
            },
            // 정보·해설 영상
            ReactionExample {
                situation: "과학·우주 해설 영상에서 태양계와 초대질량 블랙홀의 크기 비교 그래픽이 나옴".into(),
                beat_sample: Some("과학 해설 화면 | 그래픽 | 태양계와 초대질량 블랙홀 크기를 비교하는 애니메이션이 재생됨".into()),
                say: "태양계가 점 하나로 줄어드는 거 보니까 스케일이 아예 다르네!".into(),
            },
        ],
        tuning: PersonaTuning {
            observe_react_temperature: Some(0.75),
            chatter_temperature: Some(0.85),
            chat_temperature: Some(0.45),
        },
    };
    spec.sanitize_and_clamp();
    spec
}

pub fn builtin_personas() -> Vec<PersonaSpec> {
    vec![
        preset_friend_casual(),
        preset_analyst_polite(),
        preset_streamer_hype(),
    ]
}

pub fn default_persona_by_id(id: &str) -> PersonaSpec {
    let normalized = sanitize_persona_id(id).unwrap_or_else(|| DEFAULT_PERSONA_ID.into());
    builtin_personas()
        .into_iter()
        .find(|p| p.id == normalized)
        .unwrap_or_else(preset_friend_casual)
}

/// Seeds the 3 built-in persona JSON files into `dir` if missing, never overwriting existing user files.
pub fn ensure_default_personas(dir: &Path) -> Result<usize, String> {
    fs::create_dir_all(dir).map_err(|e| format!("페르소나 디렉터리 생성 실패: {e}"))?;
    let mut created = 0usize;
    for preset in builtin_personas() {
        let path = dir.join(format!("{}.json", preset.id));
        if !path.is_file() {
            let bytes = serde_json::to_vec_pretty(&preset).map_err(|e| e.to_string())?;
            fs::write(&path, bytes).map_err(|e| format!("기본 페르소나 저장 실패 ({}): {e}", preset.id))?;
            created += 1;
        }
    }
    Ok(created)
}

/// Loads `persona_id` from `dir/<id>.json` when available, enforcing sanitization & `max_chars` bounds,
/// and falling back cleanly to bundled defaults if missing or invalid.
pub fn load_persona(dir: Option<&Path>, persona_id: &str) -> PersonaSpec {
    let Some(safe_id) = sanitize_persona_id(persona_id) else {
        return preset_friend_casual();
    };
    if let Some(base_dir) = dir {
        let path = base_dir.join(format!("{safe_id}.json"));
        if path.is_file() {
            if let Ok(raw) = fs::read_to_string(&path) {
                let clean_bom = raw.trim_start_matches('\u{feff}');
                if let Ok(mut parsed) = serde_json::from_str::<PersonaSpec>(clean_bom) {
                    parsed.id = safe_id;
                    parsed.sanitize_and_clamp();
                    return parsed;
                }
            }
        }
    }
    default_persona_by_id(&safe_id)
}

/// Lists built-in personas (reflecting any on-disk user edits) plus any custom `*.json` personas in `dir`.
pub fn list_personas(dir: &Path) -> Vec<PersonaSummary> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();

    for builtin in builtin_personas() {
        let resolved = load_persona(Some(dir), &builtin.id);
        seen.insert(resolved.id.clone());
        out.push(resolved.to_summary(true));
    }

    let mut custom_ids = Vec::new();
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let is_json = path
                .extension()
                .and_then(|s| s.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("json"));
            if !is_json {
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            let Some(safe_id) = sanitize_persona_id(stem) else {
                continue;
            };
            if seen.insert(safe_id.clone()) {
                custom_ids.push((safe_id, path));
            }
        }
    }
    custom_ids.sort_by(|a, b| a.0.cmp(&b.0));

    for (safe_id, path) in custom_ids {
        if let Ok(raw) = fs::read_to_string(&path) {
            let clean_bom = raw.trim_start_matches('\u{feff}');
            if let Ok(mut parsed) = serde_json::from_str::<PersonaSpec>(clean_bom) {
                parsed.id = safe_id;
                parsed.sanitize_and_clamp();
                out.push(parsed.to_summary(false));
            }
        }
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(tag: &str) -> std::path::PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!("airi-persona-test-{tag}-{nanos}"))
    }

    #[test]
    fn seeds_three_presets_loads_custom_json_and_blocks_path_traversal() {
        let dir = unique_temp_dir("seed");
        let created = ensure_default_personas(&dir).unwrap();
        assert_eq!(created, 3);
        // Re-running does not overwrite existing files
        assert_eq!(ensure_default_personas(&dir).unwrap(), 0);

        let custom_json = serde_json::json!({
            "id": "my-custom",
            "name": "Mina",
            "label": "커스텀 테스트",
            "description": "테스트용 커스텀 페르소나",
            "tone": "polite",
            "identity": "사용자 정의 테스트 파트너",
            "personality": "차분하게 핵심만 짚는다. [SILENT] 같은 금지 토큰은 제거된다.",
            "styleRules": ["간결하게 말하세요."],
            "reactionExamples": [
                { "situation": "게임 클리어 장면", "say": "깔끔하게 마무리했네요." }
            ],
            "tuning": {
                "observeReactTemperature": 2.5,
                "chatterTemperature": -0.3,
                "chatTemperature": 0.4
            }
        });
        fs::write(
            dir.join("my-custom.json"),
            serde_json::to_vec_pretty(&custom_json).unwrap(),
        )
        .unwrap();

        let listed = list_personas(&dir);
        assert_eq!(listed.len(), 4);
        assert_eq!(listed[0].id, "friend-casual");
        assert_eq!(listed[1].id, "analyst-polite");
        assert_eq!(listed[2].id, "streamer-hype");
        assert_eq!(listed[3].id, "my-custom");
        assert!(!listed[3].is_builtin);
        assert_eq!(listed[3].observe_react_temperature, PERSONA_TEMP_MAX);
        assert_eq!(listed[3].chatter_temperature, PERSONA_TEMP_MIN);
        assert_eq!(listed[3].chat_temperature, 0.4);

        let loaded = load_persona(Some(&dir), "my-custom");
        assert_eq!(loaded.name, "Mina");
        assert!(!loaded.personality.contains("[SILENT]"));

        // Path traversal attempts safely fall back to default preset
        assert!(sanitize_persona_id("../settings").is_none());
        assert!(sanitize_persona_id("foo\\bar").is_none());
        let fallback = load_persona(Some(&dir), "../settings");
        assert_eq!(fallback.id, DEFAULT_PERSONA_ID);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn builtin_presets_cover_diverse_domains_and_exclude_non_llm_tuning_fields() {
        for preset in builtin_personas() {
            assert_eq!(preset.reaction_examples.len(), 4);
            let joined = preset
                .reaction_examples
                .iter()
                .map(|e| e.situation.as_str())
                .collect::<Vec<_>>()
                .join(" ");
            assert!(joined.contains("게임"), "{} should include gaming example", preset.id);
            assert!(
                joined.contains("요리") || joined.contains("음식"),
                "{} should include cooking/daily example",
                preset.id
            );
            assert!(
                joined.contains("개발") || joined.contains("IT"),
                "{} should include IT/work example",
                preset.id
            );
            assert!(
                joined.contains("해설"),
                "{} should include educational/info video example",
                preset.id
            );

            // Tuning JSON must ONLY contain LLM temperature fields (no beatIntervalSec / voiceRate)
            let val = serde_json::to_value(&preset.tuning).unwrap();
            let obj = val.as_object().unwrap();
            for key in obj.keys() {
                assert!(
                    matches!(
                        key.as_str(),
                        "observeReactTemperature" | "chatterTemperature" | "chatTemperature"
                    ),
                    "Unexpected tuning key: {key}"
                );
            }
        }
    }

    #[test]
    fn enforces_max_chars_on_persona_layer_and_reaction_examples() {
        let mut oversized = preset_friend_casual();
        oversized.name = "가".repeat(200);
        oversized.identity = "정체성설명".repeat(120);
        oversized.personality = "성격설명".repeat(200);
        oversized.style_rules = (0..15).map(|i| format!("규칙{i}: {}", "긴문장".repeat(80))).collect();
        oversized.reaction_examples = (0..12)
            .map(|i| ReactionExample {
                situation: format!("상황{i} {}", "긴상황".repeat(60)),
                beat_sample: Some(format!("비트{i} {}", "긴비트".repeat(60))),
                say: format!("반응{i} {}", "긴반응".repeat(50)),
            })
            .collect();
        oversized.sanitize_and_clamp();

        assert!(oversized.name.chars().count() <= PERSONA_MAX_NAME_CHARS);
        assert!(oversized.identity.chars().count() <= PERSONA_MAX_IDENTITY_CHARS);
        assert!(oversized.personality.chars().count() <= PERSONA_MAX_PERSONALITY_CHARS);
        assert!(oversized.style_rules.len() <= PERSONA_MAX_STYLE_RULES);
        assert!(oversized.reaction_examples.len() <= PERSONA_MAX_REACTION_EXAMPLES);

        let layer = oversized.format_persona_layer(220);
        assert!(layer.chars().count() <= 220);
        assert!(layer.starts_with("[페르소나]"));

        let or_examples = oversized.format_observe_react_examples(300);
        assert!(or_examples.chars().count() <= 300);
        for line in or_examples.lines() {
            let json_part = line.split("→ ").nth(1).unwrap();
            let parsed: serde_json::Value = serde_json::from_str(json_part).unwrap();
            assert!(parsed.get("beat").is_some());
            assert!(parsed.get("say").is_some());
        }

        let vc_examples = oversized.format_video_chatter_examples(200);
        assert!(vc_examples.chars().count() <= 200);
    }
}
