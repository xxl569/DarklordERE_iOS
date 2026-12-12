//! CP932 (Shift-JIS) 解码、975 对 UIF 外字→简体中文替换表、变量内插与消息控制码解析。

use std::collections::HashMap;
use std::path::Path;

use encoding_rs::SHIFT_JIS;
use serde::Deserialize;

use crate::error::LcseResult;

/// 原盘 `uif_config.json` 内置的 975 个源字符（生僻/繁日字）。
pub const DEFAULT_UIF_SOURCE_CHARS: &str = "確認啓動領戯龜標題鼡鵤堯鶺鷽鬨讚鐔鰡嗚鹹嘸蕋喞鑢渮鮠烱額鞁槇蔘讌貎筴鐚遙鰮鞨裃懃烏顳鶯哢過嘔熱驗濳這蘰艨呑靉狢鼕茖齋竰髪靜髮銛閙澀櫓麗澤餓魯轢鯲軟噴夥間爾険養設進們時為許戰対遠獸脇訓栄暫復樣類敵剛経結覚軽問凜麼東糾終話還種預総関閉現漸強純語齣毀滅緩詢質説傾揮廃続囲離絶歩朶責罵異皺頭満剣撃敗讓場劇襲懐憤緊視鋭陳実臓連鵞勢鮮紅膚潰勝堅毎傷歴楽見証応邊擾悪長鋒極―巓鉄渾躱濃拡歓継談顕薩遅鈍貪郷雖渇識員別興獲両開処並積態張試難請練門鄰備飾簡単構櫃鼈驚訝寛環顧貼紙牆損畢業掃衛淨棟層帯親紹謝鶲圖導絆際嘆擁変煉術創瑤務倫詳細講齒論齧亜墜選擇厳鉤掲報約調級鐘達転頓謂嚇臉順暢匯賢鰊囂騒轟観殺較霧閃釈該専紛縦記憶歳獎雑陣鼇貴響隊評塊槍値馬鏡組縁勲喪換諾衆繞鎮農運納規資齢鬧負項尋奮戸揺計劃給猟摂奪費須僅虧維隠晩嬰霊線脳陰駲圧蘊麌鳴煩悩麁賛陽課擠黨鰤閑賦躍幇補穏訴齡鉋議適紀挙義誰顔諍滲焔藍緑纏伝検査産誤錯鯔聯習筆駆誕減優擬礎帥愛鎖奨厖討厭倣覩慮頬汚漬顫違痙攣熾暈縮蕩紐瘋頂貫則鞴擺節潔験亀繃鵺穢潤縫麭勁誠絲覧遺檸蝕躪錚撫鳧団職飯鵐鵄瀕臨闖鶫鍛魚塗労輪罷頻測綻電賽弾龍鷆飛邁斬鴒頚側悶鷄縛陸鋤簾嘗騙餔諒艱鰰襍飽喚聡慣謙藹痩績謡詞遜颪竅襾鵁鴾餽儂駁皷點協懶誘鶇騰書薬豐罰妬犠繊蒼矚聞鎬謀風鶸濁鯣膩賞徹貝殻麩漲唖釿溝雛艶夾憂隴釁諷縷揚渋鰛鬥偸爍鷏幀揀邏輯賭護贏庫脹撓鑑廏繼鰒逓絨竪羅馼輩財撲膰鶏釐醫飄頼緒閲読樹蔭叢飢腸轆盤嘩償鮓嬌懇宮懲窺襯寵偉媽歯誡採篭髱軣鱇窪體輸圓貢頸紋饐鈎顆鑚觧荵濶詛審參瘡贖華売塵牽師腫顏詐編滾釖軌饋爛濺針焼珎織翹唄賠鵝鐇顎僊聳籌執鹽鏈雜婦馴駕馭霑粛閧倆鈩顯鰾鱚鷁餌懴趨憊鍄壷頽喩攅掻鳥桜鍜祕蛯撹勧諧飲荅漢縄澆賜閣嚢臍畳買購銭驤銀攤鉱藝謬偽鶤搾歛墾痺鞆渙蠑衵蝨钁髢蹠帰銘攬療輔斉茣巣濘嘖黴瀾蠏鉗湊蘇豈吶瑣獰統喬躰圍嚶闊鯆轌権鵙褄頃驕譏凍輙鑞縺洶謹擱淪虜誼詣鑿羈塁諡鍠縡貞綿鰻騎貭儀侶碩憫釘擲絎賎險鋺煥昿褻涜辯竜蔔懾剤頑靭懸擣鏥嚀諸鞐釟梱錮鱆誇鱗獄謐朧髞闍栲漣豼鑒渦竡階苺饒薐飆嘯鎧凱鍖鱶濫贐闢晉搶寧訪競鵈賻絞貍倶鉛馳瀉鍵釣溌餅聖厠綢驛貨謾驟鑰顛鮹繆蘿貶蝿漿詭瞼鬪瑪嗇訊撥藪僂緋齦欽鈿監湯膠襪狽醤錻筬錢輝袙慶觸誂椦轄聰譴鯉蘚臥舗憚鵯隣貮鍋瀝帋顱黌鉐壇庁娯燦館軒躊瞞渉絡済遼膓暁窮齊賊輓鐙諜谺蹌鰕軍禍癆讒鳰嫻鰈轍鰄鮨鮗謎絋園甎羇梶営樛裝迚駛廂袰酘載";

/// 原盘 `uif_config.json` 内置的 975 个目标字符（简体中文）。
pub const DEFAULT_UIF_TARGET_CHARS: &str = "确认启动领戏吗标题您唉啊嗯哼吱娅呃咕呜嘿呒咿唧叽吖啪啵额舔吧嘭嚓喵呲唷呢喔嘎卡嘞乌噢哎咔过呕热嘟唿这喏噶吞呸诶啦噼噘喱发噗咚哧喽嘣噜丽泽饿鲁啰咪软喷伙间尔险养设进们时为许战对远兽胁训荣暂复样类敌刚经结觉轻问你么东纠终话还种预总关闭现渐强纯语沉毁灭缓询质说倾挥废续围离绝步朵责骂异皱头满剑击败让场剧袭怀愤紧视锐陈实脏连撑势鲜红肤溃胜坚每伤历乐见证应边扰恶长锋极—巅铁浑躲浓扩欢继谈显萨迟钝贪乡虽渴识员别兴获两开处拼积态张试难请练门另备饰简单构柜桌惊讶宽环顾贴纸墙损毕业扫卫净栋层带亲绍谢摔图导绊际叹拥变炼术创她务伦详细讲份论哪亚坠选择严够揭报约调级钟达转顿谓吓脸顺畅汇贤趟嚣骚轰观杀较雾闪释该专纷纵记忆岁嘈杂阵厉贵响队评块枪值马镜组缘勋丧换诺众绕镇农运纳规资龄闹负项寻奋户摇计划给猎摄夺费须仅亏维隐晚婴灵线脑阴咧压蕴挡鸣烦恼躺赞阳课挤奶哟闲赋跃帮补稳诉办跑议适纪举义谁颜睁渗焰蓝绿缠传检查产误错咦联习笔驱诞减优拟础帅爱锁奖庞讨厌仿囔虑颊污渍颤违痉挛炽晕缩荡扭疯顶贯则瘾摆节洁验龟绷盯秽润缝碰劲诚丝览遗拧蚀躏挣抚谎团职饭吵歧濒临闯喂锻鱼涂劳轮罢频测绽电赛弹咙瞪飞迈斩脖颈侧闷踢缚陆锄帘尝骗阱谅艰糕嘀饱唤聪惯谦蔼瘦绩谣词逊觑窍撅咖啡捂哝驳懂爸协懒诱嘻腾书药丰罚妒牺纤苍瞩闻搞谋风扯浊胳腻赏彻贝壳傻涨哑嗒沟雏艳夹忧拢衅讽缕扬涩耍诈偷烁丢帧捡逻辑赌护赢库胀挠鉴嘬娆磕递绒竖罗眶辈财扑咂鸡疙瘩飘赖绪阅读树荫丛饥肠辘盘哗偿眯娇恳宫惩窥衬宠伟妈齿诫踩笼烫嗨甩挖啤输圆贡嚎纹瞄钩颗钻撬舀肮诅审掺疮赎华卖尘牵师肿噩眨编滚偎轨馈烂溅针烧撸织翘呗赔鹅糙颚呔耸筹执拖链唬妇驯驾驭玷肃憋俩哆嗦尴尬裤饵忏趋惫喳壶颓喻攒搔鸟樱钮哔嗬搅劝谐饮唰汉绳浇赐阁囊脐叠买购钱镶银摊矿艺谬伪砍榨敛啃痹瘫痪抠咻哒氧嗡搐归铭拦疗辅齐獠巢泞啧霉澜犷钳凑苏岂呐琐狞统瞧坝榉嘤阔趴蹋权扔撵顷骄讥冻拴邋遢汹谨搁沦虏谊诣凿羁垒涣嗳垛贞绵鳗骑嗖仪侣硕悯钉掷嗲贱盔蹭焕旷亵渎辩龙臊慑剂顽韧悬捣抿咛诸掐扒捆锢绑垮鳞狱谧胧膛拽烤涟漪漩涡遛阶呦饶棱飙啸铠凯吆嚷滥妩呛岿抢宁访竞盼汩绞洼俱铅驰泻键钓泼饼圣厕绸烘货谩骤钥颠撇缪萝贬蝇浆诡睑桩玛啬讯拨梆搂绯龈钦踮监汤胶袜狈酱狰嘁瞟辉帕庆叼掰屌辖绌谴鲤藓卧铺惮怔邻咝锅沥唣颅妮刁坛厅娱灿馆轩踌瞒涉络济辽糗晓穷咱贼惋蹬谍晾跄塌军祸唠搀砸娴砰辙棵垃圾谜逛园砖挲呯营鲠媲睽驶厢拄缰载";

/// 变量池读取回调接口，用于 `\x04` / `\x05` / `\x06` 字符串变量内插。
pub trait VarLookup {
    /// 读取 `scope=0` (`int[]`) 变量。
    fn lookup_int(&self, idx: usize) -> i32;
    /// 读取 `scope=4` (`str[]`) 原始 CP932 字节串。
    fn lookup_str_raw(&self, idx: usize) -> &[u8];
    /// 读取 `scope=12` (`common_int[]`) 变量。
    fn lookup_common_int(&self, idx: usize) -> i32;
}

/// 空变量查询实现（用于无变量上下文的纯解码场景）。
pub struct EmptyVarLookup;

impl VarLookup for EmptyVarLookup {
    fn lookup_int(&self, _idx: usize) -> i32 {
        0
    }
    fn lookup_str_raw(&self, _idx: usize) -> &[u8] {
        &[]
    }
    fn lookup_common_int(&self, _idx: usize) -> i32 {
        0
    }
}

/// 消息控制码分词结果（对应 `SC 44` phase 1 跳表）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MessageToken {
    /// 可见正文片段（已完成 CP932 解码 + 975 外字映射）。
    Text(String),
    /// `\x01`：强制换行 (`NewLine`)。
    NewLine,
    /// `\x02`：等待点击/翻页 (`WaitClick`)。
    WaitClick,
    /// `\x03`：清空消息框 (`ClearWindow`)。
    ClearWindow,
}

#[derive(Debug, Deserialize)]
struct UifConfigFile {
    character_substitution: Option<UifCharSub>,
}

#[derive(Debug, Deserialize)]
struct UifCharSub {
    enable: bool,
    source_characters: String,
    target_characters: String,
}

/// CP932 + 975 外字字符替换解码器。
#[derive(Debug, Clone)]
pub struct TextDecoder {
    sub_map: HashMap<char, char>,
    enabled: bool,
}

impl Default for TextDecoder {
    fn default() -> Self {
        Self::new_builtin()
    }
}

impl TextDecoder {
    /// 使用内置 975 对原盘 UIF 外字替换表构造解码器。
    pub fn new_builtin() -> Self {
        Self::from_pairs(DEFAULT_UIF_SOURCE_CHARS, DEFAULT_UIF_TARGET_CHARS, true)
    }

    /// 按源/目标字符串构造替换表。
    pub fn from_pairs(source: &str, target: &str, enabled: bool) -> Self {
        let mut sub_map = HashMap::with_capacity(source.chars().count());
        for (src, dst) in source.chars().zip(target.chars()) {
            sub_map.insert(src, dst);
        }
        Self { sub_map, enabled }
    }

    /// 从 `uif_config.json` 加载字符替换表；若文件不存在或未启用替换则回退内置表。
    pub fn from_uif_config_file(path: &Path) -> LcseResult<Self> {
        let content = std::fs::read_to_string(path)?;
        let cfg: UifConfigFile = serde_json::from_str(&content)?;
        if let Some(cs) = cfg.character_substitution {
            Ok(Self::from_pairs(
                &cs.source_characters,
                &cs.target_characters,
                cs.enable,
            ))
        } else {
            Ok(Self::new_builtin())
        }
    }

    /// 返回当前加载的字符映射对数（原盘应为 975）。
    pub fn substitution_count(&self) -> usize {
        self.sub_map.len()
    }

    /// 是否启用了 UIF 字符替换。
    pub fn is_substitution_enabled(&self) -> bool {
        self.enabled
    }

    /// 在原始 CP932 字节流上执行 `\x04`/`\x05`/`\x06` 变量内插（严格遵循 `0x460410` 语义）。
    pub fn interpolate_raw(&self, raw: &[u8], vars: &dyn VarLookup) -> Vec<u8> {
        let mut out = Vec::with_capacity(raw.len());
        let mut i = 0;
        while i < raw.len() {
            let b = raw[i];
            if b == 0 {
                break;
            }
            // Shift-JIS 双字节首字节直接原样抄写 2 字节，防止尾字节误判控制码
            if (0x81..=0x9F).contains(&b) || (0xE0..=0xFC).contains(&b) {
                out.push(b);
                if i + 1 < raw.len() {
                    out.push(raw[i + 1]);
                    i += 2;
                } else {
                    i += 1;
                }
                continue;
            }
            match b {
                0x04 if i + 5 <= raw.len() => {
                    let idx = u32::from_le_bytes([
                        raw[i + 1],
                        raw[i + 2],
                        raw[i + 3],
                        raw[i + 4],
                    ]) as usize;
                    let val = vars.lookup_int(idx);
                    out.extend_from_slice(val.to_string().as_bytes());
                    i += 5;
                }
                0x05 if i + 5 <= raw.len() => {
                    let idx = u32::from_le_bytes([
                        raw[i + 1],
                        raw[i + 2],
                        raw[i + 3],
                        raw[i + 4],
                    ]) as usize;
                    let s = vars.lookup_str_raw(idx);
                    let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
                    out.extend_from_slice(&s[..end]);
                    i += 5;
                }
                0x06 if i + 5 <= raw.len() => {
                    let idx = u32::from_le_bytes([
                        raw[i + 1],
                        raw[i + 2],
                        raw[i + 3],
                        raw[i + 4],
                    ]) as usize;
                    let val = vars.lookup_common_int(idx);
                    out.extend_from_slice(val.to_string().as_bytes());
                    i += 5;
                }
                _ => {
                    out.push(b);
                    i += 1;
                }
            }
        }
        out
    }

    /// 仅做 CP932 解码（不做 UIF 替换，适用于内部文件名/脚本名）。
    pub fn decode_cp932_raw(&self, raw: &[u8]) -> String {
        let end = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
        let (cow, _, _) = SHIFT_JIS.decode(&raw[..end]);
        cow.into_owned()
    }

    /// 对已解码的 Unicode 字符串应用 975 对 UIF 外字→简体中文替换。
    pub fn apply_substitution(&self, text: &str) -> String {
        if !self.enabled || self.sub_map.is_empty() {
            return text.to_string();
        }
        text.chars()
            .map(|c| *self.sub_map.get(&c).unwrap_or(&c))
            .collect()
    }

    /// 完整管线：变量内插 → CP932 解码 → 975 外字映射。
    pub fn decode_with_vars(&self, raw: &[u8], vars: &dyn VarLookup) -> String {
        let expanded = self.interpolate_raw(raw, vars);
        let decoded = self.decode_cp932_raw(&expanded);
        self.apply_substitution(&decoded)
    }

    /// 无变量内插时的便捷解码：CP932 → 975 外字映射。
    pub fn decode_display(&self, raw: &[u8]) -> String {
        let decoded = self.decode_cp932_raw(raw);
        self.apply_substitution(&decoded)
    }

    /// 将解码后的消息文本拆分为 `SC 44` 控制码分词序列（`\x01`/`\x02`/`\x03`）。
    pub fn tokenize_message(decoded: &str) -> Vec<MessageToken> {
        let mut tokens = Vec::new();
        let mut buf = String::new();
        for ch in decoded.chars() {
            match ch {
                '\x01' => {
                    if !buf.is_empty() {
                        tokens.push(MessageToken::Text(std::mem::take(&mut buf)));
                    }
                    tokens.push(MessageToken::NewLine);
                }
                '\x02' => {
                    if !buf.is_empty() {
                        tokens.push(MessageToken::Text(std::mem::take(&mut buf)));
                    }
                    tokens.push(MessageToken::WaitClick);
                }
                '\x03' => {
                    if !buf.is_empty() {
                        tokens.push(MessageToken::Text(std::mem::take(&mut buf)));
                    }
                    tokens.push(MessageToken::ClearWindow);
                }
                '\0' => break,
                _ => buf.push(ch),
            }
        }
        if !buf.is_empty() {
            tokens.push(MessageToken::Text(buf));
        }
        tokens
    }

    /// 将消息转为纯展示摘要（去除 `\x02`/`\x03`，把 `\x01` 折为空格，裁剪尾空格，用于存档摘要与 Backlog）。
    pub fn plain_summary(decoded: &str) -> String {
        let mut out = String::with_capacity(decoded.len());
        let mut last_space = false;
        for ch in decoded.chars() {
            match ch {
                '\x01' => {
                    if !out.is_empty() && !last_space {
                        out.push(' ');
                        last_space = true;
                    }
                }
                '\x02' | '\x03' | '\0' => {}
                _ => {
                    out.push(ch);
                    last_space = ch.is_whitespace();
                }
            }
        }
        out.trim().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct MockVars;
    impl VarLookup for MockVars {
        fn lookup_int(&self, idx: usize) -> i32 {
            if idx == 4 { 12 } else { 0 }
        }
        fn lookup_str_raw(&self, idx: usize) -> &[u8] {
            if idx == 1 { b"ev101a" } else { b"" }
        }
        fn lookup_common_int(&self, idx: usize) -> i32 {
            if idx == 85 { 3 } else { 0 }
        }
    }

    #[test]
    fn builtin_uif_table_has_exact_975_pairs() {
        assert_eq!(DEFAULT_UIF_SOURCE_CHARS.chars().count(), 975);
        assert_eq!(DEFAULT_UIF_TARGET_CHARS.chars().count(), 975);
        let dec = TextDecoder::new_builtin();
        assert_eq!(dec.substitution_count(), 975);
        assert_eq!(dec.apply_substitution("確認"), "确认");
        assert_eq!(dec.apply_substitution("要結束游戯龜？"), "要结束游戏吗？");
    }

    #[test]
    fn interpolation_and_message_tokens_work() {
        let dec = TextDecoder::new_builtin();
        let mut raw = b"No:".to_vec();
        raw.push(0x04);
        raw.extend_from_slice(&4u32.to_le_bytes());
        raw.push(b'-');
        raw.push(0x05);
        raw.extend_from_slice(&1u32.to_le_bytes());
        raw.push(b'-');
        raw.push(0x06);
        raw.extend_from_slice(&85u32.to_le_bytes());
        let s = dec.decode_with_vars(&raw, &MockVars);
        assert_eq!(s, "No:12-ev101a-3");

        let toks = TextDecoder::tokenize_message("角色\x01\x01「台词」\x02\x03");
        assert_eq!(
            toks,
            vec![
                MessageToken::Text("角色".to_string()),
                MessageToken::NewLine,
                MessageToken::NewLine,
                MessageToken::Text("「台词」".to_string()),
                MessageToken::WaitClick,
                MessageToken::ClearWindow,
            ]
        );
    }
}
