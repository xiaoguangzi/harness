use std::io::{Cursor, Read};

use serde_json::{Value, json};
use zip::ZipArchive;

use super::*;

fn deck() -> Value {
    json!({
        "title": "Harness 2027 产品路线图", "subtitle": "从编码助手到可交付的工作台",
        "kicker": "年度规划", "author": "产品团队", "date": "2026 年 12 月",
        "slides": [
            {"type": "agenda", "title": "今天讨论什么", "items": ["现状与结论", "关键指标", "能力地图", "方案对比", "版本节奏", "下一步"]},
            {"type": "section", "title": "现状与结论", "lead": "先看数据，再谈取舍"},
            {"type": "stats", "title": "交付类任务已经成为增长主力", "kicker": "关键指标", "lead": "文档、表格与演示的请求量在一个季度内翻倍",
             "stats": [{"value": "2.3×", "label": "文档类任务增长", "note": "对比上一季度"}, {"value": "41%", "label": "以文件交付结束", "note": "含 Word、Excel、PPT"}, {"value": "1.8s", "label": "生成耗时中位数"}],
             "bullets": ["**结论**：质量而非速度是当前短板", "版式一致性直接影响用户是否二次编辑"], "source": "来源：[内部示例数据](https://example.com/data)"},
            {"type": "cards", "title": "四项能力决定交付质量", "items": [
                {"title": "版式引擎", "text": "模型只描述内容，位置、字号与留白由渲染器决定。"},
                {"title": "原生图表", "text": "图表带内嵌数据，打开后可以直接修改。"},
                {"title": "文本适配", "text": "按中英文字符宽度估算行数，放不下就要求拆页。"},
                {"title": "主题配色", "text": "五套配色，封面、表格与图表保持一致。"}]},
            {"type": "compare", "title": "语义版式优于让模型画坐标",
             "left": {"title": "语义版式", "bullets": ["输出短、速度快", "风格稳定", "不会溢出页面"]},
             "right": {"title": "自由绘制脚本", "bullets": ["依赖 Node 或 Python 环境", "每次效果不同", "需要渲染后反复修正"]}},
            {"type": "table", "title": "版本节奏按季度推进", "headers": ["版本", "时间", "重点", "状态"],
             "rows": [["1.0", "Q1", "版式引擎与主题", "进行中"], ["1.1", "Q2", "模板导入与母版复用", "计划"], ["1.2", "Q3", "图片与图标", "计划"]]},
            {"type": "chart", "title": "文件交付占比持续上升", "bullets": ["四个季度连续增长", "演示文稿增速最快"],
             "chart": {"kind": "column", "categories": ["Q1", "Q2", "Q3", "Q4"], "series": [{"name": "文档", "values": [12, 18, 26, 33]}, {"name": "演示", "values": [5, 9, 17, 28]}]}},
            {"type": "chart", "title": "Word 仍是最常见的交付格式", "chart": {"kind": "doughnut", "categories": ["Word", "PowerPoint", "Excel"], "series": [{"name": "占比", "values": [48, 32, 20]}]}},
            {"type": "timeline", "title": "三步完成一次交付", "items": [
                {"title": "收集", "text": "检索并核对事实来源"}, {"title": "组织", "text": "选择版式，写出结论式标题"},
                {"title": "生成", "text": "一次工具调用写出原生文件"}, {"title": "复核", "text": "在桌面端预览并继续编辑"}]},
            {"type": "bullets", "title": "接下来两周要完成的事", "bullets": ["用真实任务回归十份样例", "补充图片版式", "收集用户对配色的偏好"], "callout": "先把默认效果做到可以直接发出去"},
            {"type": "quote", "quote": "好的默认值，比一百个选项更有用。", "by": "设计原则"},
            {"type": "closing", "title": "谢谢", "lead": "欢迎讨论"}
        ]
    })
}

fn report() -> Value {
    json!({
        "title": "Office 交付质量改进报告", "subtitle": "版式引擎的设计与取舍", "kicker": "技术报告",
        "author": "Harness 团队", "date": "2026 年 12 月 22 日", "cover": true, "toc": true,
        "blocks": [
            {"type": "heading", "text": "执行摘要"},
            {"type": "paragraph", "text": "生成的文件需要**直接可以发出去**。本报告说明渲染器如何用 `语义模型` 保证版式，详见 [项目主页](https://example.com/harness)。"},
            {"type": "stats", "stats": [{"value": "3", "label": "支持格式"}, {"value": "5", "label": "配色主题"}, {"value": "11", "label": "幻灯片版式"}]},
            {"type": "callout", "title": "结论", "text": "把排版决定权交给渲染器，模型只负责内容。"},
            {"type": "heading", "text": "二、设计原则"},
            {"type": "heading", "text": "2.1 内容与版式分离", "level": 2},
            {"type": "bullets", "items": ["标题、列表、表格用真实样式", "  嵌套层级靠缩进表达", "导航窗格与目录可用"]},
            {"type": "numbered", "items": ["校验输入", "渲染部件", "原子写入"]},
            {"type": "bullets", "items": ["**样式**：标题与正文各有样式", "**配色**：六套主题保持一致", "**图表**：数据可以继续编辑"]},
            {"type": "cards", "items": [{"title": "版式引擎", "text": "位置、字号与留白由渲染器决定。"}, {"title": "原生图表", "text": "图表带内嵌数据，打开后可以直接修改。"}]},
            {"type": "compare", "left": {"title": "自由绘制脚本", "bullets": ["每次效果不同", "需要反复修正"]}, "right": {"title": "语义版式", "bullets": ["风格稳定", "不会溢出页面"]}},
            {"type": "timeline", "items": [{"title": "Q1", "text": "版式引擎与主题"}, {"title": "Q2", "text": "模板导入与母版复用"}]},
            {"type": "page_break"},
            {"type": "heading", "text": "数据", "level": 3},
            {"type": "table", "caption": "表 1  格式与实现", "headers": ["格式", "实现", "图表数", "覆盖率"], "rows": [["Word", "原生 WordprocessingML", "5", "92%"], ["PowerPoint", "版式引擎", "5", "88%"], ["Excel", "rust_xlsxwriter", "5", "95%"]]},
            {"type": "table", "caption": "表 2  覆盖率", "headers": ["格式", "本期", "上期"], "rows": [["Word", "92%", "71%"], ["PowerPoint", "88%", "—"], ["Excel", "95%", "80%"]]},
            {"type": "chart", "caption": "图 1  生成耗时（毫秒）", "chart": {"kind": "bar", "categories": ["Word", "PowerPoint", "Excel"], "series": [{"name": "耗时", "values": [18, 34, 22]}]}},
            {"type": "chart", "caption": "图 2  请求量", "chart": {"kind": "column", "categories": ["Q1", "Q2", "Q3", "Q4"], "series": [{"name": "文档", "values": [12, 18, 26, 33]}, {"name": "演示", "values": [5, 9, 17, 28]}]}},
            {"type": "chart", "caption": "图 3  占比", "chart": {"kind": "doughnut", "categories": ["Word", "PowerPoint", "Excel"], "series": [{"name": "占比", "values": [48, 32, 20]}]}},
            {"type": "quote", "text": "默认值决定了大多数人看到的样子。", "by": "设计笔记"},
            {"type": "code", "text": "office_create {\n  format: \"docx\"\n}"},
            {"type": "callout", "tone": "warning", "text": "超长内容会被要求拆分，而不是溢出页面。"}
        ]
    })
}

fn book() -> Value {
    json!({"title": "季度销售汇总", "sheets": [{
        "name": "销售", "note": "示例数据，单位：元",
        "columns": [{"name": "区域"}, {"name": "日期", "format": "date"}, {"name": "销量", "format": "integer", "total": "sum", "bar": true},
                    {"name": "单价", "format": "cny"}, {"name": "金额", "format": "cny"}, {"name": "达成率", "format": "percent", "total": "average"}],
        "rows": [["华东", "2026-10-01", 1200, 35.5, {"formula": "C{row}*D{row}"}, 0.93], ["华南", "2026-11-01", 900, 36, {"formula": "C{row}*D{row}"}, 1.04], ["华北", "2026-12-01", 700, 34, {"formula": "C{row}*D{row}"}, 0.81]],
        "chart": {"kind": "column", "x": "区域", "y": ["销量"]}
    }]})
}

fn build(format: Format, document: Value) -> Vec<u8> {
    render(format, document, Theme::named(Theme::DEFAULT).unwrap())
        .unwrap()
        .0
}

fn parts(bytes: &[u8]) -> Vec<(String, String)> {
    let mut zip = ZipArchive::new(Cursor::new(bytes)).unwrap();
    (0..zip.len())
        .filter_map(|i| {
            let mut file = zip.by_index(i).unwrap();
            let name = file.name().to_string();
            (name.ends_with(".xml") || name.ends_with(".rels")).then(|| {
                let mut text = String::new();
                file.read_to_string(&mut text).unwrap();
                (name, text)
            })
        })
        .collect()
}

#[test]
fn samples_render_into_well_formed_packages() {
    let samples = Theme::NAMES.into_iter().flat_map(|theme| {
        [
            (theme, Format::Docx, report()),
            (theme, Format::Pptx, deck()),
            (theme, Format::Xlsx, book()),
        ]
    });
    for (theme, format, document) in samples {
        let (bytes, _) = render(format, document, Theme::named(theme).unwrap()).unwrap();
        let parts = parts(&bytes);
        for (name, xml) in &parts {
            let parsed = roxmltree::Document::parse(xml).unwrap_or_else(|e| panic!("{name}: {e}"));
            // Every relationship a part refers to must be declared for it.
            let (dir, file) = name.rsplit_once('/').unwrap_or(("", name));
            let rels = format!("{dir}/_rels/{file}.rels");
            let rels = parts.iter().find(|(n, _)| *n == rels);
            for id in parsed
                .descendants()
                .flat_map(|n| n.attributes())
                .filter(|a| a.namespace() == Some(ooxml::NS_R) && a.name() != "dm")
            {
                let declared = format!(r#"Id="{}""#, id.value());
                assert!(
                    rels.is_some_and(|(_, xml)| xml.contains(&declared)),
                    "{name}: {} is not declared",
                    id.value()
                );
            }
        }
        if matches!(format, Format::Pptx) {
            assert!(parts.iter().any(|(_, xml)| xml.contains("<a:hlinkClick")));
        }
        // HARNESS_OFFICE_SAMPLES=dir keeps the files for a visual check.
        if let Ok(dir) = std::env::var("HARNESS_OFFICE_SAMPLES") {
            save(
                &Path::new(&dir).join(format!("{theme}.{}", format.extension())),
                &bytes,
                true,
            )
            .unwrap();
        }
        let file = tempfile::Builder::new()
            .suffix(&format!(".{}", format.extension()))
            .tempfile()
            .unwrap();
        std::fs::write(file.path(), &bytes).unwrap();
        let text = crate::tools::office::extract(file.path()).unwrap();
        let expected = match format {
            Format::Docx => "执行摘要",
            Format::Pptx => "四项能力决定交付质量",
            Format::Xlsx => "华东",
        };
        assert!(text.contains(expected), "{text}");
    }
}

/// With HARNESS_OFFICE_SAMPLES=dir, also renders every `name.docx.json` in it.
#[test]
fn saved_models_render() {
    let Ok(dir) = std::env::var("HARNESS_OFFICE_SAMPLES") else {
        return;
    };
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let target = path.with_extension("");
        let format = target.extension().unwrap().to_str().unwrap();
        let format = serde_json::from_value(json!(format)).unwrap();
        let model = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        save(&target, &build(format, model), true).unwrap();
    }
}

#[test]
fn bad_models_are_rejected_with_their_location() {
    let cases = [
        (
            Format::Pptx,
            json!({"title": "A", "slides": [{"type": "cards", "title": "B", "items": []}]}),
            "slides[0]: cards needs",
        ),
        (
            Format::Pptx,
            json!({"title": "A", "slides": [{"type": "bullets", "title": "B", "bullets": ["长".repeat(2000)]}]}),
            "too much text",
        ),
        (
            Format::Pptx,
            json!({"title": "A", "slides": [{"type": "section", "title": "B", "extra": 1}]}),
            "slides[0]",
        ),
        (
            Format::Docx,
            json!({"title": "A", "blocks": [{"type": "table", "headers": ["A", "B"], "rows": [["x"]]}]}),
            "blocks[0]",
        ),
        (
            Format::Docx,
            json!({"title": "A", "blocks": [{"type": "paragraph", "text": "\u{000b}"}]}),
            "XML-invalid",
        ),
        (
            Format::Docx,
            json!({"title": "A", "blocks": [{"type": "chart", "chart": {"kind": "pie", "categories": ["a"], "series": [{"name": "s", "values": []}]}}]}),
            "0 values",
        ),
        (
            Format::Xlsx,
            json!({"sheets": [{"name": "S", "columns": [{"name": "ID"}], "rows": [[9007199254740992u64]]}]}),
            "exact range",
        ),
    ];
    for (format, document, expected) in cases {
        let error = render(format, document, Theme::named("slate").unwrap()).unwrap_err();
        let error = format!("{error:#}");
        assert!(error.contains(expected), "{error}");
    }
}

#[test]
fn a_stringified_document_is_accepted() {
    let document = Value::String(book().to_string());
    assert!(build(Format::Xlsx, document).starts_with(b"PK"));
}

/// The document part of a report with the given blocks.
fn body(blocks: Value) -> String {
    let bytes = build(Format::Docx, json!({"title": "A", "blocks": blocks}));
    let (_, xml) = parts(&bytes)
        .into_iter()
        .find(|(name, _)| name == "word/document.xml")
        .unwrap();
    xml
}

#[test]
fn only_short_tables_are_kept_on_one_page() {
    let table = |count: usize| {
        let rows = vec![["名称", "说明"]; count];
        let xml = body(json!([{"type": "table", "headers": ["A", "B"], "rows": rows}]));
        // Two cells per row, the header included.
        xml.split("<w:tr>")
            .skip(1)
            .filter(|row| row.contains("<w:keepNext/>"))
            .count()
    };
    assert_eq!(table(4), 4);
    // The header and first row, and the last two.
    assert_eq!(table(40), 3);
}

#[test]
fn a_page_break_adds_no_empty_page() {
    let blocks = json!([
        {"type": "callout", "text": "B"}, {"type": "page_break"}, {"type": "heading", "text": "C"}
    ]);
    let xml = body(blocks);
    // Space below the table could fall on a page of its own.
    let next = r#"</w:tbl><w:p><w:pPr><w:pStyle w:val="Rule"/><w:pageBreakBefore/>"#;
    assert!(xml.contains(next), "{xml}");
}

#[test]
fn charts_come_with_a_picture() {
    for (format, document, part) in [
        (Format::Docx, report(), "word/document.xml"),
        (Format::Pptx, deck(), "ppt/slides/slide9.xml"),
    ] {
        let bytes = build(format, document);
        let mut zip = ZipArchive::new(Cursor::new(&bytes)).unwrap();
        assert!(zip.file_names().any(|name| name.ends_with(".emf")));
        let mut xml = String::new();
        zip.by_name(part).unwrap().read_to_string(&mut xml).unwrap();
        assert!(xml.contains("<c:chart ") && xml.contains("<mc:Fallback>"));
    }
    // The chart is read once, although the file names it for two applications.
    let file = tempfile::Builder::new().suffix(".pptx").tempfile().unwrap();
    std::fs::write(file.path(), build(Format::Pptx, deck())).unwrap();
    let text = crate::tools::office::extract(file.path()).unwrap();
    assert_eq!(text.matches("- 演示: Q1=5").count(), 1, "{text}");
}

#[test]
fn formulas_store_their_results() {
    let bytes = build(Format::Xlsx, book());
    let (_, sheet) = parts(&bytes)
        .into_iter()
        .find(|(name, _)| name.ends_with("sheet1.xml"))
        .unwrap();
    assert!(sheet.contains("<v>42600</v>"), "{sheet}");
}

#[test]
fn strings_never_become_formulas() {
    let bytes = build(
        Format::Xlsx,
        json!({"sheets": [{"name": "S", "columns": [{"name": "A"}], "rows": [["=1+1"]]}]}),
    );
    assert!(parts(&bytes).iter().all(|(_, xml)| !xml.contains("<f>")));
}
