# Goals and scope

## Objectives

- Provide a consistent foundation for new Rust microservices.
- Reduce repetitive infrastructure implementation.
- Promote reliability, security, observability, and testability.
- Enable human developers and AI agents to follow established architectural patterns.
- Allow infrastructure capabilities to be adopted independently, according to project requirements.

## Cross-Language Consistency

RMT, GMT, and PMT should share common operational contracts for:

- Configuration
- Logging
- Tracing and metrics
- Error handling
- Service lifecycle
- Messaging and resilience
- Security
- Testing and deployment

These contracts are not yet defined. RMT will help define them: each milestone should document the contract it introduces, drawing on existing applications where useful. GMT and PMT can then be aligned with the agreed contracts.

Each template should implement these contracts using established libraries, conventions, and features appropriate to its language.

Where practical, shared conformance tests should verify equivalent behaviour across all three templates.

## AI-Assisted Development

RMT is designed to support AI-assisted software development without depending on a specific model or agent.

Architecture, engineering conventions, and implementation decisions should be documented through:

- `AGENTS.md`
- Architecture Decision Records (ADRs)
- Reference implementations
- Automated tests
- Complementary skills maintained in SkillStack

Agents should reuse existing capabilities rather than regenerate infrastructure code or introduce alternative architectural patterns without justification.

The template must remain usable independently of AI agents.

## Scope

RMT is not intended to become a new application framework.

Infrastructure integrations should remain optional. Reusable libraries and abstractions should be introduced only when justified by demonstrated requirements.

The objective is to provide a reliable engineering foundation that allows developers and AI agents to focus on business requirements rather than repeatedly solving infrastructure problems.
