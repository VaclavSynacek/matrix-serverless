# A fresh staging stack has no previous artifact. Only enable rollback when
# a specific versioned artifact has been retained in the current bucket.
variable "rollback_artifact" {
  type = object({
    key        = string
    version_id = string
  })
  default = null
}
resource "aws_lambdaweb_function_revision" "rollback" {
  count         = var.rollback_artifact == null ? 0 : 1
  function_name = aws_lambdaweb_function.probe.function_name
  lifecycle { create_before_destroy = true }
  build_config {
    code_config {
      s3_object {
        bucket     = module.artifact.release.bucket
        key        = var.rollback_artifact.key
        version_id = var.rollback_artifact.version_id
      }
    }
    runtime_config { runtime = "nodejs26.x" }
  }
  service_config {
    execution_role_arn              = local.runtime_role_arn
    timeout_seconds                 = 120
    max_concurrency_per_environment = 64
    environment_variables           = local.runtime_environment
  }
}
variable "use_rollback" { default = false }
