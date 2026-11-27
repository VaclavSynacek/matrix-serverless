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

resource "aws_dynamodb_table" "matrix" {
  name                        = var.name
  billing_mode                = "PAY_PER_REQUEST"
  hash_key                    = "pk"
  range_key                   = "sk"
  deletion_protection_enabled = var.deletion_protection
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
    name      = aws_dynamodb_table.matrix.name
    arn       = aws_dynamodb_table.matrix.arn
    hash_key  = aws_dynamodb_table.matrix.hash_key
    range_key = aws_dynamodb_table.matrix.range_key
  }
}
