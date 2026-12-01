//! Compare a discovery + target read with expanding the initial head/tail read.
use super::{json, make_server, read, text_content, write_fixture, ResultStyle, TestDir};

#[tokio::test]
async fn representative_overflow_retrieval_bytes() {
    let dir = TestDir::new();
    let server = make_server(dir.path());
    for (name,source,selector) in [
        ("wide.json",json!({"first":"x".repeat(30_000),"target":{"answer":"needle"},"last":"y".repeat(30_000)}).to_string(),"/target"),
        ("report.md",format!("# Report\n## First\n{}\n## Target\nneedle\n## Last\n{}\n","first payload\n".repeat(2000),"last payload\n".repeat(2000)),"Report > Target")
    ] {
        let path=write_fixture(&dir,name,&source);
        let auto=read(&server,&path,json!({"max_output_bytes":4096,"line_numbers":false}),ResultStyle::Model).await;
        assert!(text_content(&auto).contains("table of contents"));
        let selected=read(&server,&path,json!({"select":selector,"line_numbers":false}),ResultStyle::Model).await;
        assert!(text_content(&selected).contains("needle"));
        let first=read(&server,&path,json!({"on_overflow":"head_tail","max_output_bytes":4096,"line_numbers":false}),ResultStyle::Model).await;
        assert!(!text_content(&first).contains("needle"));
        let expanded=read(&server,&path,json!({"on_overflow":"head_tail","max_output_bytes":source.len()*2,"limit":source.lines().count()+1,"head_lines":source.lines().count()+1,"tail_lines":0,"line_numbers":false}),ResultStyle::Model).await;
        assert!(text_content(&expanded).contains("needle"));
        let auto_bytes=serde_json::to_vec(&auto).unwrap().len()+serde_json::to_vec(&selected).unwrap().len();
        let expanded_bytes=serde_json::to_vec(&first).unwrap().len()+serde_json::to_vec(&expanded).unwrap().len();
        assert!(auto_bytes<expanded_bytes);
        println!("{name}: source={} bytes; auto + selection={auto_bytes} serialized bytes / 2 calls; head_tail + expanded content={expanded_bytes} serialized bytes / 2 calls",source.len());
    }
}
