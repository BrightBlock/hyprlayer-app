//! The plan fixture goal and plan scenarios share, and where it goes: the project's shared thoughts.

use std::path::{Path, PathBuf};

use hyprlayer_core::runtime::library::CreateDocumentRequest;
use hyprlayer_server::client::RpcClient;
use hyprlayer_server::rpc::Request;

use crate::{text, Journey};

/// Four phases: commands in a criterion's last span or its fence, run from a heading's or a
/// `Run from` line's directory, manual checks beside them, and a box inside a fence.
pub const PLAN: &str = "---\ntitle: Counter plan\ntype: plan\nstatus: active\nauthor: e2e\n---\n\n\
# Counter plan\n\n## Phase 1: Count\n\n### Changes Required\n\nRaise the counter.\n\n\
```md\n- [ ] a box inside a fence is not a criterion\n```\n\n\
### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter reaches 3: `test \"$(cat counter.txt)\" -ge 3`\n\n\
#### Manual Verification:\n- [ ] The counter reads well\n\n\
## Phase 2: Keep\n\n### Success Criteria\n\n#### Automated Verification:\n\
- [ ] Counter file exists\n\
- [ ] The root is a directory: `test -d .`\n\n\
#### Manual Verification:\n- [ ] Nobody minds the file\n\n\
## Phase 3: App\n\n### Success Criteria\n\n#### Automated Verification (from `app/`):\n\
- [ ] Marker is in the app dir: `test -f marker.txt`\n\
- [ ] The app is a directory: `test -d .`\n\
- [ ] The app sits in the repo (`gh` alone would pass):\n  ```sh\n  test -f ../README.md &&\n    test -f marker.txt\n  ```\n\n\
#### Manual Verification:\n- [ ] The app dir looks right\n\n\
## Phase 4: Again\n\n### Success Criteria\n\n#### Automated Verification:\n\nRun these from `./app`:\n\n\
- [ ] Marker still there: `test -f marker.txt`\n\
- [ ] A sample payload:\n  ```json\n  {\"a\": 1}\n  ```\n";

/// The project's shared thoughts dir, found through a seed note.
pub async fn shared_thoughts(j: &mut Journey, client: &RpcClient, project: &str) -> PathBuf {
    let seed = j
        .call(
            client,
            Request::CreateDoc {
                input: CreateDocumentRequest {
                    project_repo_path: Some(project.to_string()),
                    scope: "shared".into(),
                    doc_type: "note".into(),
                    title: "Seed".into(),
                    date: "2026-01-01".into(),
                    ticket: None,
                    tags: vec![],
                },
            },
        )
        .await
        .expect("create_doc");
    let resolved = j
        .call(
            client,
            Request::ResolveDocPath {
                id: text(&seed, "/id"),
            },
        )
        .await
        .expect("resolve_doc_path");
    let shared = Path::new(&text(&resolved, ""))
        .ancestors()
        .nth(2)
        .expect("<shared>/notes/<file>")
        .to_path_buf();
    j.alias(shared.display().to_string(), "$SHARED");
    shared
}
