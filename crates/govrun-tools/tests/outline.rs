use govrun_tools::outline::outline;

fn rows(ext: &str, src: &str) -> Vec<String> {
    outline(ext, src).lines().map(str::to_string).collect()
}

#[test]
fn rust() {
    let src = "use x;\n\npub struct A {\n    b: u8,\n}\n\nimpl A {\n    pub fn new() -> Self {\n        A { b: 0 }\n    }\n\n    const fn size() -> u8 { 1 }\n}\n\nmod tests {\n    fn t() {}\n}\n";
    assert_eq!(
        rows("rs", src),
        vec![
            "L3-6  struct A",
            "L7-14  impl A",
            "L8-11  fn new",
            "L12-14  fn size",
            "L15-17  mod tests",
            "L16-17  fn t",
            "total 17 lines, 162 bytes",
        ]
    );
}

#[test]
fn python() {
    let src = "import os\n\nclass A:\n    def f(self):\n        pass\n\n    async def g(self):\n        pass\n\ndef main():\n    pass\n";
    assert_eq!(
        rows("py", src),
        vec![
            "L3-9  class A",
            "L4-6  def f",
            "L7-9  async def g",
            "L10-11  def main",
            "total 11 lines, 109 bytes",
        ]
    );
}

#[test]
fn typescript() {
    let src = "const local = 1;\nexport const API = 2;\nexport default function main() {}\ninterface Props {\n  a: string;\n}\nclass Box {}\ntype Id = string;\n";
    assert_eq!(
        rows("ts", src),
        vec![
            "L2-2  export const API",
            "L3-3  export function main",
            "L4-6  interface Props",
            "L7-7  class Box",
            "L8-8  type Id",
            "total 8 lines, 137 bytes",
        ]
    );
}

#[test]
fn go() {
    let src = "package main\n\ntype Server struct {\n}\n\nfunc (s *Server) Run() {\n}\n\nfunc main() {\n}\n";
    assert_eq!(
        rows("go", src),
        vec![
            "L3-5  type Server",
            "L6-8  func Run",
            "L9-10  func main",
            "total 10 lines, 82 bytes",
        ]
    );
}

#[test]
fn markdown() {
    let src = "# Title\ntext\n## One\n```\n# not a heading\n```\n## Two\n### Deep\n";
    assert_eq!(
        rows("md", src),
        vec![
            "L1-8  h1 Title",
            "L3-6  h2 One",
            "L7-8  h2 Two",
            "L8-8  h3 Deep",
            "total 8 lines, 60 bytes",
        ]
    );
}

#[test]
fn toml_and_yaml() {
    let toml = "name = \"x\"\n[package]\nversion = \"1\"\n[dependencies]\nserde = \"1\"\n";
    let r = rows("toml", toml);
    assert_eq!(r[0], "L1-1  key name");
    assert_eq!(r[1], "L2-2  table package");
    assert!(r.iter().any(|l| l == "L4-4  table dependencies"));
    let yaml = "name: ci\non:\n  push: {}\njobs:\n  build: {}\n";
    assert_eq!(
        rows("yaml", yaml),
        vec![
            "L1-1  key name",
            "L2-3  key on",
            "L4-5  key jobs",
            "total 5 lines, 42 bytes"
        ]
    );
}

#[test]
fn unknown_uses_markers_and_rows_are_capped() {
    let src: String = (1..=120).map(|i| format!("row {i}\n")).collect();
    assert_eq!(
        rows("log", &src)[..3],
        [
            "L1-50  line row 1",
            "L51-100  line row 51",
            "L101-120  line row 101"
        ]
    );
    let many: String = (0..130).map(|i| format!("fn f{i}() {{}}\n")).collect();
    let out = outline("rs", &many);
    assert_eq!(out.lines().filter(|l| l.starts_with('L')).count(), 120);
    assert!(out.contains("… and 10 more"));
}
