terraform {
  required_providers {
    aws = { source = "hashicorp/aws", version = ">= 6.74.0" }
  }
}

variable "name" {
  description = "Deployment name used for the runtime and durable resources."
  type        = string
  validation {
    condition     = can(regex("^[a-z][a-z0-9-]{2,38}[a-z0-9]$", var.name))
    error_message = "Use a lowercase deployment name of 4 to 40 characters."
  }
}

variable "hostname" {
  description = "Permanent Matrix server name and CloudFront alias. Changing this changes Matrix IDs."
  type        = string
  validation {
    condition     = length(var.hostname) <= 253 && length(split(".", var.hostname)) >= 2 && alltrue([for label in split(".", var.hostname) : can(regex("^[a-z0-9]([a-z0-9-]{0,61}[a-z0-9])?$", label))])
    error_message = "Use a lowercase DNS hostname without a scheme, port or path."
  }
}

variable "route53_zone_id" {
  description = "Optional existing public Route 53 hosted zone. When null, configure DNS using dns_target."
  type        = string
  default     = null
}

variable "certificate_arn" {
  description = "Existing us-east-1 ACM certificate covering hostname."
  type        = string
}

variable "archive" {
  description = "Path to a current ARM64 build archive with the Rust addon and Node 26 bootstrap."
  type        = string
}

variable "users" {
  description = "Managed Matrix roster. Passwords are issued separately and never passed to OpenTofu."
  type        = map(object({ display_name = string }))
}

variable "advertise_simplified_sliding_sync" {
  description = "Advertise the tested unstable simplified Sliding Sync profile for Element X. Does not advertise a newer stable Matrix version."
  type        = bool
  default     = false
}

variable "enable_push_alarms" {
  description = "Opt in to recurring CloudWatch monitoring charges for push."
  type        = bool
  default     = false
}

variable "push_alarm_topic_arn" {
  description = "Optional existing SNS topic for push dead-letter alarms."
  type        = string
  default     = null
}

variable "push_archive" {
  description = "Optional worker ZIP from scripts/package-push-worker.sh. Enables the Element gateway only; do not enable before a delivery rehearsal."
  type        = string
  default     = null
}

variable "recovery_days" {
  type    = number
  default = 35
}

variable "deletion_protection" {
  description = "Protect the durable database from accidental deletion, including replacement."
  type        = bool
  default     = true
}

data "aws_caller_identity" "current" {}

# Matrix user and room IDs depend on the server name. Refuse an in-place
# rename rather than letting a routine revision silently fork the identity.
resource "terraform_data" "matrix_identity" {
  input            = var.hostname
  triggers_replace = [var.hostname]
  lifecycle { prevent_destroy = true }
}

module "storage" {
  source              = "../storage"
  name                = "${var.name}-matrix"
  recovery_days       = var.recovery_days
  deletion_protection = var.deletion_protection
  push_stream         = var.push_archive != null
}

module "users" {
  source     = "../users"
  table_name = module.storage.table.name
  users      = var.users
}

module "media" {
  source = "../media"
  name   = "${var.name}-media-${data.aws_caller_identity.current.account_id}"
}

module "runtime_role" {
  source             = "../runtime-role"
  role_prefix        = "${var.name}-"
  function_name      = var.name
  table_arn          = module.storage.table.arn
  media_arn          = module.media.bucket.arn
  fixture_partitions = false
}

variable "rollback_archive" {
  description = "Optional previous native ZIP tested with the current configuration and data. Does not roll back data or push workers."
  type        = string
  default     = null
}

variable "use_rollback" {
  description = "Serve the retained rollback archive instead of the current archive."
  type        = bool
  default     = false
}

module "artifact" {
  source           = "../artifact"
  bucket_name      = "${var.name}-code-${data.aws_caller_identity.current.account_id}"
  archive          = var.archive
  rollback_archive = var.rollback_archive
}

module "push" {
  count           = var.push_archive == null ? 0 : 1
  source          = "../push"
  name            = var.name
  archive         = var.push_archive
  table_name      = module.storage.table.name
  table_arn       = module.storage.table.arn
  stream_arn      = module.storage.table.stream_arn
  server          = var.hostname
  enable_alarms   = var.enable_push_alarms
  alarm_topic_arn = var.push_alarm_topic_arn
}

resource "aws_lambdaweb_function" "matrix" { function_name = var.name }

resource "aws_lambdaweb_function_revision" "matrix" {
  lifecycle { create_before_destroy = true }
  function_name = aws_lambdaweb_function.matrix.function_name
  build_config {
    code_config {
      s3_object {
        bucket     = module.artifact.release.bucket
        key        = module.artifact.release.key
        version_id = module.artifact.release.version_id
      }
    }
    runtime_config { runtime = "nodejs26.x" }
  }
  service_config {
    execution_role_arn              = module.runtime_role.role_arn
    timeout_seconds                 = 120
    max_concurrency_per_environment = 64
    environment_variables           = local.runtime_environment
  }
}

locals {
  runtime_environment = merge({
    MATRIX_DM_TABLE                          = module.storage.table.name
    MATRIX_DM_SERVER                         = terraform_data.matrix_identity.input
    MATRIX_DM_MEDIA_BUCKET                   = module.media.bucket.name
    MATRIX_MANAGED_USERS                     = "true"
    MATRIX_EXPERIMENTAL_ROOMS                = "true"
    MATRIX_DISABLE_DM_FIXTURE                = "true"
    MATRIX_ADVERTISE_SIMPLIFIED_SLIDING_SYNC = tostring(var.advertise_simplified_sliding_sync)
    }, var.push_archive == null ? {} : {
    MATRIX_PUSH_GATEWAY_URL    = "https://matrix.org/_matrix/push/v1/notify"
    MATRIX_PUSH_OUTBOX_ENABLED = tostring(module.push[0].enabled)
  })
}

resource "aws_lambdaweb_function_revision" "rollback" {
  count         = var.rollback_archive == null ? 0 : 1
  function_name = aws_lambdaweb_function.matrix.function_name
  lifecycle { create_before_destroy = true }
  build_config {
    code_config {
      s3_object {
        bucket     = module.artifact.rollback.bucket
        key        = module.artifact.rollback.key
        version_id = module.artifact.rollback.version_id
      }
    }
    runtime_config { runtime = "nodejs26.x" }
  }
  service_config {
    execution_role_arn              = module.runtime_role.role_arn
    timeout_seconds                 = 120
    max_concurrency_per_environment = 64
    environment_variables           = local.runtime_environment
  }
}

resource "aws_lambdaweb_function_endpoint" "matrix" {
  function_name = aws_lambdaweb_function.matrix.function_name
  endpoint_name = "matrix"
  endpoint_type = "HomeRegion"
  auth_type     = "IamAuth"
  lifecycle {
    precondition {
      condition     = !var.use_rollback || var.rollback_archive != null
      error_message = "Set rollback_archive to a tested previous ZIP before selecting rollback."
    }
  }
  revision_weight {
    revision_id = var.use_rollback && var.rollback_archive != null ? aws_lambdaweb_function_revision.rollback[0].revision_id : aws_lambdaweb_function_revision.matrix.revision_id
    weight      = 100
  }
  scaling_config { max_environments = 2 }
  throttle_config { rate_limit = 100 }
}

module "edge" {
  source          = "../edge"
  name            = var.name
  function_arn    = aws_lambdaweb_function.matrix.arn
  endpoint_arn    = aws_lambdaweb_function_endpoint.matrix.arn
  endpoint_domain = aws_lambdaweb_function_endpoint.matrix.domain_name
  custom_domain   = { hostname = var.hostname, certificate_arn = var.certificate_arn }
}

resource "aws_route53_record" "matrix" {
  count   = var.route53_zone_id == null ? 0 : 1
  zone_id = var.route53_zone_id
  name    = var.hostname
  type    = "A"
  alias {
    name                   = module.edge.distribution.domain_name
    zone_id                = module.edge.distribution.hosted_zone_id
    evaluate_target_health = false
  }
}

output "push_failure_monitor" {
  value = one(module.push[*].failure_monitor)
  precondition {
    condition     = var.push_archive != null || (!var.enable_push_alarms && var.push_alarm_topic_arn == null)
    error_message = "Push monitoring requires a push worker archive."
  }
}

output "public_url" {
  value      = "https://${var.hostname}"
  depends_on = [module.edge, aws_route53_record.matrix]
}
output "dns_target" { value = module.edge.distribution }
output "table_name" { value = module.storage.table.name }
output "media_bucket" { value = module.media.bucket.name }
