//! vsm-core：C 端与 S 端共享的数据模型与协议定义。
//!
//! 约定：C→S 只传语义化意图（[`Intent`]），不传坐标、按键或脚本片段。

use serde::{Deserialize, Serialize};

/// 协议版本；两端不一致时 C 端应拒绝连接并提示升级。
pub const PROTOCOL_VERSION: u32 = 1;

/// 一个被托管的平台账号。登录态、设备标识与浏览器内核都在 S 端。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    pub platform: String,
    pub display_name: String,
}

/// C 端提交的语义化意图。S 端按账号分区排队，由该账号的内核串行执行。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Intent {
    Follow {
        account_id: i64,
        target_uid: String,
    },
    Unfollow {
        account_id: i64,
        target_uid: String,
    },
    Comment {
        account_id: i64,
        target_id: String,
        text: String,
    },
}

/// 意图被接受后的回执。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskAck {
    pub task_id: u64,
    pub queued: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intent_round_trips_through_json() {
        let intent = Intent::Follow {
            account_id: 7,
            target_uid: "123".into(),
        };
        let json = serde_json::to_string(&intent).unwrap();
        assert!(json.contains(r#""type":"follow""#));
        assert_eq!(serde_json::from_str::<Intent>(&json).unwrap(), intent);
    }
}
