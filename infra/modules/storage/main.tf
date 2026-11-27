terraform {
  required_providers {
    aws = { source = "hashicorp/aws" }
  }
}

variable "name" {
  description = "DynamoDB table name for the homeserver's durable state."
  type        = string
}

variable "recovery_days" {
  description = "Point-in-time recovery window, or null to disable it."
  type        = number
  default     = null
  validation {
    condition     = var.recovery_days == null ? true : var.recovery_days >= 1 && var.recovery_days <= 35 && floor(var.recovery_days) == var.recovery_days
    error_message = "Use a whole number of recovery days from 1 through 35, or null."
  }
}

variable "deletion_protection" {
  description = "Prevent deletion of the DynamoDB table at the AWS control plane."
  type        = bool
  default     = false
}

variable "push_stream" {
  description = "Enable a keys-only stream for the Matrix push outbox."
  type        = bool
  default     = false
}

variable "restore" {
  description = "Optional point-in-time restore into this new table from another table in the same region."
  type        = object({ source_name = string, at = string })
  default     = null
  validation {
    condition     = var.restore == null ? true : can(formatdate("YYYY-MM-DD", var.restore.at)) && can(regex("^[A-Za-z0-9_.-]{3,255}$", var.restore.source_name))
    error_message = "Specify a valid source table name and an RFC 3339 timestamp."
  }
}

resource "aws_dynamodb_table" "matrix" {
  name                        = var.name
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "pk"
  range_key                   = "sk"
  deletion_protection_enabled = var.deletion_protection
  stream_enabled              = var.push_stream
  stream_view_type            = var.push_stream ? "KEYS_ONLY" : null
  restore_source_name         = try(var.restore.source_name, null)
  restore_date_time           = try(var.restore.at, null)
  lifecycle {
    precondition {
      condition     = var.restore == null ? true : var.restore.source_name != var.name
      error_message = "A restore must target a new table, not its source table."
    }
  }
  attribute {
    name = "pk"
    type = "S"
  }
  attribute {
    name = "sk"
    type = "S"
  }
  ttl {
    attribute_name = "expires"
    enabled        = true
  }
  point_in_time_recovery {
    enabled                 = var.recovery_days != null
    recovery_period_in_days = var.recovery_days
  }
}

output "table" {
  value = {
    name       = aws_dynamodb_table.matrix.name
    arn        = aws_dynamodb_table.matrix.arn
    hash_key   = aws_dynamodb_table.matrix.hash_key
    range_key  = aws_dynamodb_table.matrix.range_key
    stream_arn = aws_dynamodb_table.matrix.stream_arn
  }
}
