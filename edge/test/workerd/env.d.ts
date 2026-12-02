/// <reference types="@cloudflare/vitest-pool-workers" />

declare module "cloudflare:test" {
  interface ProvidedEnv {
    DEVICE_ROOMS: DurableObjectNamespace;
    TEST_LOG: DurableObjectNamespace;
    CHAT_ROOMS: DurableObjectNamespace;
    PREVIEW_ROOMS: DurableObjectNamespace;
    REGISTRY_ROOMS: DurableObjectNamespace;
    USER_DIRECTORY?: DurableObjectNamespace<import("../../src/user-directory").UserDirectory>;
    BLOBS: R2Bucket;
    RELEASES: R2Bucket;
    ERRORS_DB: D1Database;
    AUTH_MODE: string;
    ADMIN_TOKEN: string;
    WORKOS_API_KEY?: string;
  }
}
