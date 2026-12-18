pub mod client;
pub mod manager;
pub mod wire;

pub use crate::agent_runtime::AgentRuntime;

pub use client::{
    AcpProcess, AcpStarter, AcpTransport, DefaultAcpStarter, build_acp_args, resolve_agy_binary,
    resolve_cline_binary,
};
pub use manager::{
    AcpConfig, AcpEvent, AcpManager, ResolvedSubagentParent, SendPromptOptions,
    SessionCreateFailedCallback, SessionCreatedCallback, StartSessionOptions,
    SubagentParentResolver,
};
pub use wire::{
    AcpPermissionOption, AcpUpdateKind, AgentModelInfo, ParsedAcpModels, ParsedPermissionRequest,
    ParsedSessionUpdate, PendingPermissionInfo, RpcError, RpcIncoming, RpcNotification,
    RpcOutgoingResponse, RpcRequest, CLINE_IMAGE_UNSUPPORTED_CODE, build_acp_prompt_blocks,
    build_acp_prompt_text, build_cline_prompt_blocks, build_initialize_params,
    build_permission_cancelled_result, build_permission_selected_result,
    build_session_cancel_params, build_session_load_params, build_session_new_params,
    build_session_prompt_params, build_session_prompt_params_with_blocks,
    build_session_set_config_option_params, build_session_set_model_params, parse_acp_models,
    parse_permission_request, parse_rpc_line, parse_session_update, select_permission_options,
};
