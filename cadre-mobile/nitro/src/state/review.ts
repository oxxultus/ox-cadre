import { createReviewEnvironmentAtoms } from "@t3tools/client-runtime/state/review";

import { connectionAtomRuntime } from "../connection/runtime.ts";

/** Git diff previews for a thread's folder, as cadre-mobile/expo's review reads them. */
export const reviewEnvironment = createReviewEnvironmentAtoms(connectionAtomRuntime);
