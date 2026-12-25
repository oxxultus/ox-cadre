import { createMcpAppEnvironmentAtoms } from "@t3tools/client-runtime/state/mcp-apps";

import { connectionAtomRuntime } from "../connection/runtime.ts";

/** MCP app requests (tool calls, resources, model context), as cadre-mobile/expo sends them. */
export const mcpAppEnvironment = createMcpAppEnvironmentAtoms(connectionAtomRuntime);
