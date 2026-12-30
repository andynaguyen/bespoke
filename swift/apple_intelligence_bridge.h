#ifndef apple_intelligence_bridge_h
#define apple_intelligence_bridge_h

typedef struct {
    char* response;
    int success; // 0 for failure, 1 for success
    char* error_message; // Only valid when success = 0
} AppleLLMResponse;

#endif /* apple_intelligence_bridge_h */