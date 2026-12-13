#[path = "../db.rs"]
mod db;
#[path = "../mcp.rs"]
mod mcp;
#[path = "../search.rs"]
mod search;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    mcp::run().await
}
