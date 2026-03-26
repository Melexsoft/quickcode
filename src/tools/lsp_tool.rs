use async_trait::async_trait;
use serde_json::Value;

use super::{Tool, ToolContext, ToolOutput};
use crate::errors::*;
use crate::lsp::{LspManager, LspOperation};

// ---------------------------------------------------------------------------
// LspTool
// ---------------------------------------------------------------------------

pub struct LspTool;

impl LspTool {
    pub fn new() -> Self {
        LspTool
    }
}

#[async_trait]
impl Tool for LspTool {
    fn name(&self) -> &str {
        "lsp"
    }

    fn description(&self) -> &str {
        "Execute an LSP (Language Server Protocol) operation such as go-to-definition, \
         find-references, hover, document symbols, workspace symbols, or go-to-implementation."
    }

    fn parameters_schema(&self) -> Value {
        serde_json::json!({
            "type": "object",
            "properties": {
                "operation": {
                    "type": "string",
                    "enum": [
                        "definition",
                        "references",
                        "hover",
                        "document_symbol",
                        "workspace_symbol",
                        "implementation"
                    ],
                    "description": "The LSP operation to execute."
                },
                "file": {
                    "type": "string",
                    "description": "Absolute file path"
                },
                "line": {
                    "type": "integer",
                    "description": "1-based line number"
                },
                "column": {
                    "type": "integer",
                    "description": "1-based column number"
                },
                "query": {
                    "type": "string",
                    "description": "Query for workspace_symbol operation"
                }
            },
            "required": ["operation"]
        })
    }

    async fn execute(&self, args: Value, ctx: &ToolContext) -> Result<ToolOutput> {
        let operation = args
            .get("operation")
            .and_then(|v| v.as_str())
            .ok_or_else(|| QuickcodeError::Tool("missing required argument: operation".into()))?;

        let file = args.get("file").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let line = args.get("line").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        let column = args.get("column").and_then(|v| v.as_u64()).unwrap_or(1) as u32;
        let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").to_string();

        let op = match operation {
            "definition" => LspOperation::GoToDefinition { file, line, col: column },
            "references" => LspOperation::FindReferences { file, line, col: column },
            "hover" => LspOperation::Hover { file, line, col: column },
            "document_symbol" => LspOperation::DocumentSymbol { file },
            "workspace_symbol" => LspOperation::WorkspaceSymbol { query },
            "implementation" => LspOperation::GoToImplementation { file, line, col: column },
            other => return Err(QuickcodeError::Tool(format!("unknown LSP operation: {}", other))),
        };

        let lsp_manager = LspManager::new(&ctx.worktree);
        let result = lsp_manager.execute(op).await?;

        let output = serde_json::to_string_pretty(&result.data)
            .unwrap_or_else(|_| result.data.to_string());

        Ok(ToolOutput::text(output))
    }
}
